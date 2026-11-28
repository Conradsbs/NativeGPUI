//! OAuth 2.0 for an installed app: the user signs in in their own browser, Google redirects to a
//! one-shot loopback listener, PKCE ties the code to this process. The refresh token lives in the
//! login Keychain; access tokens only ever live in memory.

use std::io::{self, BufRead as _, BufReader, Write as _};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use finder_sftp::Error;
use serde_json::Value;

use crate::http::{Http, Request};
use crate::text::{base64url, escape, form, random, sha256, unescape};

pub const SCOPE: &str = "https://www.googleapis.com/auth/drive";
const AUTHORIZE: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const SIGN_IN_WAIT: Duration = Duration::from_secs(10 * 60);

/// An OAuth client of type "Desktop app". Google documents that such a client's secret cannot
/// be kept secret and is not treated as one; PKCE is what protects the exchange.
#[derive(Clone, Debug)]
pub struct Client {
    pub id: String,
    pub secret: String,
    /// `https://oauth2.googleapis.com`, or a stand-in under test.
    pub token_base: String,
}

impl Client {
    pub fn new(id: &str, secret: &str) -> Client {
        Client {
            id: id.to_owned(),
            secret: secret.to_owned(),
            token_base: "https://oauth2.googleapis.com".to_owned(),
        }
    }
}

pub(crate) struct Token {
    pub(crate) access: String,
    pub(crate) until: Instant,
}

pub struct Granted {
    pub refresh: String,
    pub(crate) token: Token,
}

/// Opens Google's consent page through `open` and waits for the redirect. `cancelled` is polled
/// while waiting, so closing the sign-in in the app stops the listener at once.
pub fn sign_in(
    client: &Client,
    open: &dyn Fn(&str) -> bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Granted, Error> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let redirect = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let verifier = base64url(&random(48));
    let challenge = base64url(&sha256(verifier.as_bytes()));
    let state = base64url(&random(16));
    let url = format!(
        "{AUTHORIZE}?{}",
        form(&[
            ("client_id", &client.id),
            ("redirect_uri", &redirect),
            ("response_type", "code"),
            ("scope", SCOPE),
            ("access_type", "offline"),
            ("prompt", "consent"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", &state),
        ])
    );
    if !open(&url) {
        return Err(Error::Connect("Couldn’t open the browser to sign in.".into()));
    }
    let started = Instant::now();
    let code = loop {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        if started.elapsed() > SIGN_IN_WAIT {
            return Err(Error::Connect("Signing in to Google took too long.".into()));
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if let Some(answer) = redirected(stream, &state)? {
                    break answer?;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100))
            }
            Err(error) => return Err(error.into()),
        }
    };
    drop(listener);
    let http = Http::new();
    let reply = token_call(
        &http,
        client,
        &[
            ("code", &code),
            ("client_id", &client.id),
            ("client_secret", &client.secret),
            ("redirect_uri", &redirect),
            ("grant_type", "authorization_code"),
            ("code_verifier", &verifier),
        ],
    )?;
    let refresh = reply["refresh_token"]
        .as_str()
        .ok_or_else(|| Error::Protocol("Google sent no refresh token".into()))?
        .to_owned();
    Ok(Granted {
        refresh,
        token: token_of(&reply)?,
    })
}

/// Answers one request on the loopback port: `None` for strays such as `/favicon.ico`.
fn redirected(stream: TcpStream, state: &str) -> io::Result<Option<Result<String, Error>>> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let target = line.split_whitespace().nth(1).unwrap_or_default();
    let query = target.split_once('?').map_or("", |(_, query)| query);
    let value = |name: &str| {
        query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| *key == name)
            .map(|(_, value)| unescape(value))
    };
    let (answer, page) = match (value("code"), value("error")) {
        (Some(code), _) if value("state").as_deref() == Some(state) => {
            (Some(Ok(code)), "You’re signed in. You can close this tab and go back to cbx finder.")
        }
        (_, Some(error)) => (
            Some(Err(if error == "access_denied" {
                Error::Cancelled
            } else {
                Error::Connect(format!("Google refused the sign-in ({error})."))
            })),
            "Signing in was cancelled. You can close this tab.",
        ),
        _ => (None, ""),
    };
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>cbx finder</title>\
         <body style=\"font:15px -apple-system,sans-serif;display:grid;place-items:center;\
         height:90vh;color:#444\"><p>{page}</p>"
    );
    let status = if answer.is_some() { "200 OK" } else { "404 Not Found" };
    let mut stream = &stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    Ok(answer)
}

pub(crate) fn refresh(http: &Http, client: &Client, refresh: &str) -> Result<Token, Error> {
    let reply = token_call(
        http,
        client,
        &[
            ("client_id", &client.id),
            ("client_secret", &client.secret),
            ("refresh_token", refresh),
            ("grant_type", "refresh_token"),
        ],
    )?;
    token_of(&reply)
}

/// Ends the grant at Google; the app forgets the token whatever the answer.
pub fn revoke(client: &Client, refresh: &str) {
    let url = format!("{}/revoke?token={}", client.token_base, escape(refresh));
    let headers = [("Content-Type", "application/x-www-form-urlencoded")];
    let _ = Http::new().send(&Request {
        method: "POST",
        url: &url,
        headers: &headers,
        body: Some(b""),
        timeout: Some(15.),
    });
}

fn token_call(http: &Http, client: &Client, pairs: &[(&str, &str)]) -> Result<Value, Error> {
    let body = form(pairs);
    let url = format!("{}/token", client.token_base);
    let headers = [("Content-Type", "application/x-www-form-urlencoded")];
    let response = http.send(&Request {
        method: "POST",
        url: &url,
        headers: &headers,
        body: Some(body.as_bytes()),
        timeout: Some(20.),
    })?;
    let reply: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    if response.status == 200 {
        return Ok(reply);
    }
    if matches!(response.status, 429 | 500..=599) {
        // Google's side stumbled: the caller sends it again like a dropped connection.
        let text = format!("Google answered {}.", response.status);
        return Err(io::Error::new(io::ErrorKind::ConnectionReset, text).into());
    }
    Err(match reply["error"].as_str() {
        // The user revoked access, changed their password, or the grant expired.
        Some("invalid_grant") => Error::Connect(SIGNED_OUT.into()),
        Some(error) => Error::Connect(format!("Google refused the sign-in ({error}).")),
        None => Error::Connect(format!("Google answered {}.", response.status)),
    })
}

pub const SIGNED_OUT: &str = "Your Google Drive sign-in has expired. Sign in again.";

fn token_of(reply: &Value) -> Result<Token, Error> {
    let access = reply["access_token"]
        .as_str()
        .ok_or_else(|| Error::Protocol("Google sent no access token".into()))?;
    let lasts = reply["expires_in"].as_u64().unwrap_or(3600);
    Ok(Token {
        access: access.to_owned(),
        // Renew a minute early so a request never leaves with a token about to lapse.
        until: Instant::now() + Duration::from_secs(lasts.saturating_sub(60)),
    })
}

/// The refresh tokens, one Keychain item per Google account.
pub mod keychain {
    use super::*;

    const SECURITY: &str = "/usr/bin/security";
    pub const SERVICE: &str = "cbx finder Google Drive";

    pub fn find(account: &str) -> Option<String> {
        let output = Command::new(SECURITY)
            .args(["find-generic-password", "-s", SERVICE, "-a", account, "-w"])
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let token = String::from_utf8(output.stdout).ok()?;
        let token = token.trim_end_matches('\n');
        (output.status.success() && !token.is_empty()).then(|| token.to_owned())
    }

    /// The signed-in account, without reading any secret.
    pub fn accounts() -> Vec<String> {
        let Ok(output) = Command::new(SECURITY)
            .args(["find-generic-password", "-s", SERVICE])
            .stderr(Stdio::null())
            .output()
        else {
            return Vec::new();
        };
        parse_accounts(&String::from_utf8_lossy(&output.stdout))
    }

    pub(crate) fn parse_accounts(dump: &str) -> Vec<String> {
        let mut found = Vec::new();
        for item in dump.split("keychain: ").skip(1) {
            let attribute = |name: &str| {
                let at = item.find(&format!("\"{name}\"<blob>=\""))?;
                let rest = &item[at + name.len() + 10..];
                Some(rest[..rest.find("\"\n")?].to_owned())
            };
            if attribute("svce").as_deref() == Some(SERVICE) {
                if let Some(account) = attribute("acct").filter(|a| !found.contains(a)) {
                    found.push(account);
                }
            }
        }
        found
    }

    pub fn store(account: &str, token: &str) -> bool {
        if token.contains('\n') {
            return false;
        }
        let child = Command::new(SECURITY)
            .args(["add-generic-password", "-U", "-s", SERVICE, "-a", account])
            .args(["-l", "Google Drive (cbx finder)", "-w"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else {
            return false;
        };
        // `-w` last makes security prompt twice on stdin, so the token never shows in `ps`.
        let written = child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{token}\n{token}\n").as_bytes());
        child.wait().is_ok_and(|status| status.success()) && written.is_ok()
    }

    pub fn forget(account: &str) -> bool {
        Command::new(SECURITY)
            .args(["delete-generic-password", "-s", SERVICE, "-a", account])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
}
