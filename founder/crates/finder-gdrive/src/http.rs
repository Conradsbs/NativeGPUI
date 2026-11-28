//! Blocking HTTPS over one shared `NSURLSession`: the system's TLS, proxies and HTTP/2, no
//! extra stack in the process. Nothing is cached on disk or in memory between requests.

use std::io;
use std::sync::mpsc::sync_channel;

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2_foundation::{
    NSData, NSError, NSHTTPCookieAcceptPolicy, NSHTTPURLResponse, NSMutableURLRequest, NSString,
    NSURL, NSURLRequestCachePolicy, NSURLResponse, NSURLSession, NSURLSessionConfiguration,
};

pub(crate) struct Request<'a> {
    pub(crate) method: &'a str,
    pub(crate) url: &'a str,
    pub(crate) headers: &'a [(&'a str, &'a str)],
    pub(crate) body: Option<&'a [u8]>,
    pub(crate) timeout: Option<f64>,
}

#[derive(Debug)]
pub(crate) struct Response {
    pub(crate) status: u16,
    pub(crate) body: Vec<u8>,
    pub(crate) location: Option<String>,
    pub(crate) range: Option<String>,
}

pub(crate) struct Http {
    session: Retained<NSURLSession>,
}

// NSURLSession is documented as safe to use from any thread.
unsafe impl Send for Http {}
unsafe impl Sync for Http {}

impl Http {
    pub(crate) fn new() -> Http {
        autoreleasepool(|_| {
            let config = NSURLSessionConfiguration::ephemeralSessionConfiguration();
            config.setURLCache(None);
            config.setRequestCachePolicy(NSURLRequestCachePolicy::ReloadIgnoringLocalCacheData);
            config.setHTTPShouldSetCookies(false);
            config.setHTTPCookieAcceptPolicy(NSHTTPCookieAcceptPolicy::Never);
            config.setHTTPCookieStorage(None);
            config.setURLCredentialStorage(None);
            config.setHTTPMaximumConnectionsPerHost(6);
            config.setTimeoutIntervalForRequest(25.);
            config.setWaitsForConnectivity(false);
            Http {
                session: NSURLSession::sessionWithConfiguration(&config),
            }
        })
    }

    pub(crate) fn send(&self, request: &Request) -> io::Result<Response> {
        // A background thread has no pool of its own: without this every request's
        // Objective-C temporaries would live until the thread ends, which for the app is days.
        autoreleasepool(|_| self.send_in_pool(request))
    }

    fn send_in_pool(&self, request: &Request) -> io::Result<Response> {
        let url = NSURL::URLWithString(&NSString::from_str(request.url))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "bad URL"))?;
        let ns = NSMutableURLRequest::requestWithURL(&url);
        ns.setHTTPMethod(&NSString::from_str(request.method));
        if let Some(timeout) = request.timeout {
            ns.setTimeoutInterval(timeout);
        }
        for (name, value) in request.headers {
            ns.setValue_forHTTPHeaderField(Some(&NSString::from_str(value)), &NSString::from_str(name));
        }
        if let Some(body) = request.body {
            ns.setHTTPBody(Some(&NSData::with_bytes(body)));
        }
        let (send, receive) = sync_channel::<io::Result<Response>>(1);
        let done = RcBlock::new(
            move |data: *mut NSData, response: *mut NSURLResponse, error: *mut NSError| {
                let result = autoreleasepool(|_| unsafe { answer(data, response, error) });
                let _ = send.try_send(result);
            },
        );
        let task = unsafe { self.session.dataTaskWithRequest_completionHandler(&ns, &done) };
        task.resume();
        drop(task);
        receive
            .recv()
            .unwrap_or_else(|_| Err(io::Error::other("the request was dropped")))
    }
}

impl Drop for Http {
    fn drop(&mut self) {
        // A session holds its delegate queue and connections until it is invalidated.
        self.session.invalidateAndCancel();
    }
}

unsafe fn answer(
    data: *mut NSData,
    response: *mut NSURLResponse,
    error: *mut NSError,
) -> io::Result<Response> {
    if let Some(error) = error.as_ref() {
        let kind = match error.code() {
            // NSURLErrorTimedOut
            -1001 => io::ErrorKind::TimedOut,
            // Transient drops: connection lost, host unreachable, DNS glitch, TLS hiccup, an
            // answer cut short (a connection kept from before the Mac slept or changed network).
            -1005 | -1004 | -1003 | -1006 | -1011 | -1017 | -1200 => io::ErrorKind::ConnectionReset,
            // Offline / data not allowed.
            -1009 | -1020 => io::ErrorKind::NotConnected,
            _ => io::ErrorKind::Other,
        };
        return Err(io::Error::new(kind, error.localizedDescription().to_string()));
    }
    let response = response
        .as_ref()
        .ok_or_else(|| io::Error::other("no response"))?;
    // An http(s) task always answers with an NSHTTPURLResponse.
    let http = &*(response as *const NSURLResponse as *const NSHTTPURLResponse);
    let header = |name: &str| {
        http.valueForHTTPHeaderField(&NSString::from_str(name))
            .map(|value| value.to_string())
    };
    Ok(Response {
        status: http.statusCode().clamp(0, u16::MAX as isize) as u16,
        body: data.as_ref().map(NSData::to_vec).unwrap_or_default(),
        location: header("Location"),
        range: header("Range"),
    })
}
