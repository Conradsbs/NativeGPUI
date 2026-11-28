//! Live check against the real Google Drive, headless.
//!
//! `drive_check signin <url-file>`: writes Google's consent URL to <url-file>, waits for the
//! redirect, keeps the refresh token in the Keychain item the app uses.
//! `drive_check e2e <scratch-dir>`: works in a throwaway "cbx finder check" folder in My Drive,
//! then deletes it; also loops listings/reads to see whether memory stays flat.
//!
//! `drive_check browse [dir]`: read-only. Times what the app does at launch and on a first click
//! with a kept sign-in (session without a request, warm-up, listings), and walks two levels down.
//!
//! Needs CBX_GDRIVE_CLIENT_ID / CBX_GDRIVE_CLIENT_SECRET in the environment.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use finder_gdrive::{Client, Drive, keychain};

fn client() -> Client {
    Client::new(
        &std::env::var("CBX_GDRIVE_CLIENT_ID").expect("CBX_GDRIVE_CLIENT_ID"),
        &std::env::var("CBX_GDRIVE_CLIENT_SECRET").expect("CBX_GDRIVE_CLIENT_SECRET"),
    )
}

fn rss_kb() -> u64 {
    let out = Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or(0)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("signin") => {
            let url_file = args[2].clone();
            let (drive, refresh) = Drive::sign_in(
                client(),
                &|url| fs::write(&url_file, url).is_ok(),
                &|| false,
            )
            .expect("sign in");
            assert!(keychain::store(drive.account(), &refresh), "keychain store");
            println!("signed in as {}", drive.account());
        }
        Some("e2e") => e2e(Path::new(&args[2])),
        Some("thumbs") => {
            let account = keychain::accounts().into_iter().next().expect("no kept sign-in");
            let drive = Drive::connect(client(), &account, keychain::find(&account).unwrap()).unwrap();
            for entry in drive.list(&args[2]).unwrap() {
                let path = format!("{}/{}", args[2], entry.name);
                let thumb = drive.thumbnail(&path, 320);
                let kind = |b: &Vec<u8>| if b.starts_with(&[0xFF, 0xD8]) { "jpeg" } else if b.starts_with(b"\x89PNG") { "png" } else { "other" };
                println!("{:<50} {:?}", entry.name, thumb.map(|t| t.map(|b| (b.len(), kind(&b)))));
            }
        }
        Some("browse") => browse(args.get(2).map_or("/My Drive", String::as_str)),
        _ => eprintln!("usage: drive_check signin <url-file> | e2e <scratch-dir> | browse [dir]"),
    }
}

fn step<T>(name: &str, run: impl FnOnce() -> T) -> T {
    let at = Instant::now();
    let out = run();
    println!("  ok  {name:<44} {:>6} ms", at.elapsed().as_millis());
    out
}

fn e2e(scratch: &Path) {
    let account = keychain::accounts().into_iter().next().expect("no kept sign-in");
    // As the app has it at launch: no request yet, My Drive's id not known, so the first
    // change in My Drive has to learn it on the way.
    let named = account.clone();
    let drive = step("session for the kept sign-in (no request)", || {
        Drive::kept(client(), &account, None, move || keychain::find(&named))
    });
    println!("account: {account}");
    let top = step("list /", || drive.list("/").unwrap());
    println!("  /: {:?}", top.iter().map(|e| &e.name).collect::<Vec<_>>());
    let mine = step("list /My Drive", || drive.list("/My Drive").unwrap());
    println!("  My Drive: {} items", mine.len());
    let shared = step("list /Shared with me", || drive.list("/Shared with me").unwrap());
    println!("  Shared with me: {} items", shared.len());
    if let Some(space) = drive.statvfs("/") {
        println!("  quota: {:.1} GB free of {:.1} GB", space.available as f64 / 1e9, space.total as f64 / 1e9);
    }

    let dir = "/My Drive/cbx finder check";
    let _ = drive.remove(dir);
    step("mkdir", || drive.mkdir(dir).unwrap());
    fs::create_dir_all(scratch).unwrap();
    let small: Vec<u8> = (0..300_000u32).map(|n| (n * 7 % 251) as u8).collect();
    let large: Vec<u8> = (0..(21 << 20) as u32).map(|n| (n.wrapping_mul(2654435761) >> 24) as u8).collect();
    fs::write(scratch.join("small.bin"), &small).unwrap();
    fs::write(scratch.join("large.bin"), &large).unwrap();
    step("upload small (300 KB, multipart)", || {
        drive.upload(&scratch.join("small.bin"), &format!("{dir}/small.bin"), &mut |_, _| true).unwrap()
    });
    let mut ticks = 0;
    step("upload large (21 MB, resumable)", || {
        drive
            .upload(&scratch.join("large.bin"), &format!("{dir}/large.bin"), &mut |_, _| {
                ticks += 1;
                true
            })
            .unwrap()
    });
    println!("  progress callbacks during large upload: {ticks}");
    let listed = step("list check folder", || drive.list(dir).unwrap());
    let mut names: Vec<_> = listed.iter().map(|e| (e.name.clone(), e.attrs.size)).collect();
    names.sort();
    println!("  {names:?}");
    assert_eq!(drive.stat(&format!("{dir}/large.bin")).unwrap().size, Some(large.len() as u64));
    let range = step("read_range 64 KB @ 10 MB", || {
        drive.read_range(&format!("{dir}/large.bin"), 10 << 20, 64 << 10).unwrap()
    });
    assert_eq!(range, large[10 << 20..(10 << 20) + (64 << 10)]);
    let back = scratch.join("back.bin");
    step("download large (4 parallel ranges)", || {
        drive.download(&format!("{dir}/large.bin"), &back, &mut |_, _| true).unwrap()
    });
    assert_eq!(fs::read(&back).unwrap(), large, "large file round-trips intact");
    step("rename", || drive.rename(&format!("{dir}/small.bin"), &format!("{dir}/renamed.bin")).unwrap());
    step("server-side copy", || {
        drive.copy_data(&format!("{dir}/renamed.bin"), &format!("{dir}/copy.bin")).unwrap().unwrap()
    });
    assert_eq!(drive.read_all(&format!("{dir}/copy.bin"), 1 << 20).unwrap(), small);
    step("move to Drive trash", || drive.trash(&format!("{dir}/copy.bin")).unwrap());
    let after: Vec<_> = drive.list(dir).unwrap().into_iter().map(|e| e.name).collect();
    assert!(!after.contains(&"copy.bin".to_owned()));
    println!("  after trash: {after:?}");

    // Memory: many listings and ranged reads must not grow the process.
    let warm = rss_kb();
    let at = Instant::now();
    for n in 0..150 {
        drive.list("/My Drive").unwrap();
        drive.read_range(&format!("{dir}/large.bin"), (n % 20) << 20, 256 << 10).unwrap();
    }
    let cold = rss_kb();
    println!(
        "  memory: {} KB before, {} KB after 150 listings + 150 x 256 KB reads ({:.1} s)",
        warm,
        cold,
        at.elapsed().as_secs_f64()
    );

    step("delete check folder for good", || drive.remove(dir).unwrap());
    assert!(drive.stat(dir).is_err());
    let _ = fs::remove_dir_all(scratch);
    println!("E2E PASSED");
}

fn browse(dir: &str) {
    let account = keychain::accounts().into_iter().next().expect("no kept sign-in");
    let named = account.clone();
    let drive = step("session for the kept sign-in (no request)", || {
        Drive::kept(client(), &account, None, move || keychain::find(&named))
    });
    step("warm-up (keychain + token + My Drive id)", || drive.warm().expect("warm"));
    let top = step(&format!("list {dir}"), || drive.list(dir).expect("list"));
    println!("  {} items", top.len());
    step("list it again", || drive.list(dir).expect("list"));
    let folders: Vec<_> = top
        .iter()
        .filter(|entry| entry.attrs.kind() == finder_sftp::Kind::Dir)
        .take(6)
        .collect();
    for folder in folders {
        let path = format!("{dir}/{}", folder.name);
        let at = Instant::now();
        match drive.list(&path) {
            Ok(inside) => println!("  ok  subfolder with {:>4} items {:>26} ms", inside.len(), at.elapsed().as_millis()),
            Err(error) => println!("  FAILED subfolder: {error}"),
        }
    }
    // A cold session opening a folder two levels down, as a sidebar pin or a restored tab does.
    let named = account.clone();
    let cold = Drive::kept(client(), &account, None, move || keychain::find(&named));
    if let Some(deep) = top.iter().find(|entry| entry.attrs.kind() == finder_sftp::Kind::Dir) {
        let path = format!("{dir}/{}", deep.name);
        step("cold session: open a pinned subfolder", || cold.list(&path).expect("list"));
    }
    println!("BROWSE OK");
}
