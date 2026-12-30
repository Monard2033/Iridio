//! Small files (settings, tasks, alarms, shelf, notes) written off the
//! calling thread.
//!
//! Callers save while they hold the shared state lock, and many save on every
//! step of a slider drag. Writing there made every worker and every redraw
//! wait for the disk (and for whatever scans new files). Here the caller only
//! hands over the text; one thread writes it a moment later, atomically
//! (temp file, then rename), and the last text for a path wins.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Bursts within this time end up as one write.
const DEBOUNCE: Duration = Duration::from_millis(120);

#[derive(Default)]
struct Queue {
    items: Vec<(PathBuf, String)>,
    /// The writer holds a batch that is not on disk yet.
    busy: bool,
    started: bool,
}

fn queue() -> &'static (Mutex<Queue>, Condvar) {
    static Q: OnceLock<(Mutex<Queue>, Condvar)> = OnceLock::new();
    Q.get_or_init(|| (Mutex::new(Queue::default()), Condvar::new()))
}

fn write_now(path: &Path, content: &str) {
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let mut tmp_name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    if fs::write(&tmp, content).is_err() {
        return;
    }
    if fs::rename(&tmp, path).is_err() {
        // The target exists and could not be replaced in one step.
        let _ = fs::remove_file(path);
        let _ = fs::rename(&tmp, path);
    }
}

/// Write `content` to `path` soon, replacing the file atomically.
pub fn write_later(path: PathBuf, content: String) {
    if cfg!(test) {
        write_now(&path, &content);
        return;
    }
    enqueue(path, content);
}

fn enqueue(path: PathBuf, content: String) {
    let (lock, cv) = queue();
    let Ok(mut q) = lock.lock() else {
        write_now(&path, &content);
        return;
    };
    match q.items.iter_mut().find(|(p, _)| *p == path) {
        Some(slot) => slot.1 = content,
        None => q.items.push((path, content)),
    }
    if !q.started {
        q.started = std::thread::Builder::new()
            .name("nm-disk".into())
            .spawn(writer)
            .is_ok();
        if !q.started {
            // No thread: write here rather than lose the data.
            let batch = std::mem::take(&mut q.items);
            drop(q);
            for (p, c) in batch {
                write_now(&p, &c);
            }
            return;
        }
    }
    cv.notify_all();
}

fn writer() {
    let (lock, cv) = queue();
    loop {
        {
            let Ok(mut q) = lock.lock() else {
                return;
            };
            while q.items.is_empty() {
                q = match cv.wait(q) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
        }
        std::thread::sleep(DEBOUNCE);
        let batch = {
            let Ok(mut q) = lock.lock() else {
                return;
            };
            q.busy = !q.items.is_empty();
            std::mem::take(&mut q.items)
        };
        for (p, c) in &batch {
            write_now(p, c);
        }
        if let Ok(mut q) = lock.lock() {
            q.busy = false;
        }
        cv.notify_all();
    }
}

/// Put everything that is still waiting on disk now. Called when the app
/// quits, the session ends or the app is about to die.
pub fn flush() {
    let (lock, cv) = queue();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let batch = {
            let Ok(mut q) = lock.lock() else {
                return;
            };
            // An older batch must land before a newer text for the same file.
            while q.busy && Instant::now() < deadline {
                q = match cv.wait_timeout(q, Duration::from_millis(50)) {
                    Ok((g, _)) => g,
                    Err(_) => return,
                };
            }
            std::mem::take(&mut q.items)
        };
        if batch.is_empty() {
            return;
        }
        for (p, c) in &batch {
            write_now(p, c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_writes_land_last_one_wins_and_flush_is_immediate() {
        let dir = std::env::temp_dir().join(format!("iridio_dwq_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("data.json");
        // A burst for one file: the writer thread writes the last text.
        enqueue(file.clone(), "one".into());
        enqueue(file.clone(), "two".into());
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(fs::read_to_string(&file).unwrap(), "two");
        // Flush does not wait for the debounce.
        enqueue(file.clone(), "three".into());
        flush();
        assert_eq!(fs::read_to_string(&file).unwrap(), "three");
        assert!(!file.with_file_name("data.json.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_now_replaces_the_file_and_leaves_no_temp() {
        let dir = std::env::temp_dir().join(format!("iridio_dw_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("sub").join("data.json");
        write_now(&file, "one");
        write_now(&file, "two");
        assert_eq!(fs::read_to_string(&file).unwrap(), "two");
        assert!(!file.with_file_name("data.json.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
