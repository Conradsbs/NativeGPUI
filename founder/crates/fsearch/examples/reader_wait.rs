//! What the applier costs the index's readers while the disk is busy: how
//! long a reader waits for the index (a folder being opened asks it for its
//! sizes, the call timed here) and how much CPU the process uses.
//!
//! `reader_wait <index dir> <seconds> [busy folder]`, with something changing
//! big folders meanwhile (a browser cache, or a script that writes into one).
//! Given the busy folder, it also checks that a file added to it reaches the
//! index (a folder resting from re-lists still owes its changes).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn cpu_time() -> Duration {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    let of = |t: libc::timeval| Duration::new(t.tv_sec as u64, t.tv_usec as u32 * 1000);
    of(usage.ru_utime) + of(usage.ru_stime)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().expect("index dir"));
    let secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(20);
    let home = std::env::var("HOME").expect("HOME");
    let skip = fsearch::gated(&home).into_iter().map(|p| PathBuf::from(String::from_utf8(p).unwrap())).collect();
    let engine = fsearch::Engine::start(fsearch::Options { dir, home: home.clone(), skip: Some(skip) }).expect("engine");
    let began = Instant::now();
    while !engine.status().ready {
        std::thread::sleep(Duration::from_millis(200));
    }
    eprintln!("index ready after {:.0?}: {} entries", began.elapsed(), engine.status().entries);
    // Whatever piled up while indexing is applied first.
    std::thread::sleep(Duration::from_secs(8));

    let (cpu, clock) = (cpu_time(), Instant::now());
    let mut waits = Vec::new();
    while clock.elapsed() < Duration::from_secs(secs) {
        let asked = Instant::now();
        let _ = engine.folder_totals(Path::new(&home));
        waits.push(asked.elapsed());
        std::thread::sleep(Duration::from_millis(10));
    }
    let used = (cpu_time() - cpu).as_secs_f64() / clock.elapsed().as_secs_f64();
    waits.sort();
    let at = |q: f64| waits[((waits.len() - 1) as f64 * q) as usize].as_secs_f64() * 1000.;
    let slow = waits.iter().filter(|w| **w >= Duration::from_millis(50)).count();
    if let Some(busy) = args.next().map(PathBuf::from) {
        let name = format!("zz-marker-{}", std::process::id());
        std::fs::write(busy.join(&name), b"x").expect("marker");
        let added = Instant::now();
        let seen = loop {
            let listed = engine.children(&busy).unwrap_or_default();
            if listed.iter().any(|found| found.path.file_name().is_some_and(|n| n.to_string_lossy() == name)) {
                break true;
            }
            if added.elapsed() > Duration::from_secs(60) {
                break false;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        std::fs::remove_file(busy.join(&name)).ok();
        println!("file added to the busy folder: {} after {:.1?}", if seen { "indexed" } else { "NOT indexed" }, added.elapsed());
    }
    println!(
        "reads {}  median {:.1} ms  p95 {:.1} ms  p99 {:.1} ms  max {:.0} ms  reads over 50 ms: {}  CPU {:.0}% of a core",
        waits.len(),
        at(0.5),
        at(0.95),
        at(0.99),
        at(1.0),
        slow,
        used * 100.,
    );
}
