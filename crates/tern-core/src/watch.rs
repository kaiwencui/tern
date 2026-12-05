//! Wakes the reader of a session whose child has exited.
//!
//! A reader that sleeps inside read() (see [crate::pty::frame_reads]) hears
//! of output and of the terminal closing, but not of the child's exit while
//! something else still holds the terminal open, a background job for
//! instance. One thread for the whole process watches every such child and
//! gives the reader a wake-up call; the reader then checks for itself.

use std::collections::HashMap;
use std::io;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use libc::pid_t;

use crate::pty::{self, Kqueue};
use crate::sync::lock_ignoring_poison as lock;

type Masters = Arc<Mutex<HashMap<pid_t, Weak<OwnedFd>>>>;

struct Watch {
    kq: Arc<Kqueue>,
    /// The master of each watched child's terminal. Weak, so watching never
    /// keeps a terminal from hanging up.
    masters: Masters,
}

/// None when the queue or the thread could not be made; sessions then do
/// without framed reads.
fn watch() -> Option<&'static Watch> {
    static WATCH: OnceLock<Option<Watch>> = OnceLock::new();
    WATCH.get_or_init(|| start().ok()).as_ref()
}

fn start() -> io::Result<Watch> {
    let kq = Arc::new(Kqueue::new()?);
    let masters = Masters::default();
    let (queue, seen) = (kq.clone(), masters.clone());
    crate::session::spawn_thread("tern-exit-watch", move || run(&queue, &seen))?;
    Ok(Watch { kq, masters })
}

/// The queue lives as long as the process, in the static above.
fn run(kq: &Kqueue, masters: &Masters) {
    while let Ok((events, n)) = kq.wait::<8>() {
        for event in &events[..n] {
            // The entry stays until the reader forgets it: a process id can
            // come around again, and this event may be the earlier child's.
            let master = lock(masters)
                .get(&(event.ident as pid_t))
                .and_then(Weak::upgrade);
            if let Some(master) = master {
                pty::wake_reader(&master);
            }
        }
    }
}

/// Whether children can be watched at all.
pub(crate) fn available() -> bool {
    watch().is_some()
}

/// Has the reader on `master` woken when the child exits. False when the
/// child is already gone, and no call will come.
pub(crate) fn exit(pid: pid_t, master: &Arc<OwnedFd>) -> bool {
    let Some(watch) = watch() else { return false };
    lock(&watch.masters).insert(pid, Arc::downgrade(master));
    if watch
        .kq
        .register(pid as usize, libc::EVFILT_PROC, libc::NOTE_EXIT)
        .is_err()
    {
        lock(&watch.masters).remove(&pid);
        return false;
    }
    true
}

/// Ends the watch on a child; its reader has finished.
pub(crate) fn forget(pid: pid_t) {
    if let Some(watch) = watch() {
        lock(&watch.masters).remove(&pid);
    }
}
