//! A browser join opens both a login socket and a version probe. Keep room
//! under the bridge's eight-socket limit even as slow pings time out and
//! their legacy retries overlap the original sockets.
use super::{PingResults, Pings};
use std::{
    collections::VecDeque,
    io,
    sync::{Arc, Mutex, Weak},
};

const MAX_WORKERS: usize = 3;

struct Queue {
    list: Weak<PingResults>,
    pending: VecDeque<Box<dyn FnOnce() + Send>>,
    workers: usize,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue {
    list: Weak::new(),
    pending: VecDeque::new(),
    workers: 0,
});

pub(super) fn submit(list: &Pings, ping: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let mut queue = QUEUE.lock().unwrap();
    let list = Arc::downgrade(list);
    if !queue.list.ptr_eq(&list) {
        // Refresh replaces the list before the old screen is dropped.
        queue.pending.clear();
        queue.list = list;
    }
    if queue.workers < MAX_WORKERS {
        match std::thread::Builder::new()
            .name("horizon-ping".into())
            .spawn(drain)
        {
            Ok(_) => queue.workers += 1,
            Err(error) if queue.workers == 0 => return Err(error),
            Err(_) => {} // An existing worker will pick this up.
        }
    }
    queue.pending.push_back(Box::new(ping));
    Ok(())
}

fn drain() {
    loop {
        let mut queue = QUEUE.lock().unwrap();
        if queue.list.strong_count() == 0 {
            queue.pending.clear();
        }
        let Some(ping) = queue.pending.pop_front() else {
            queue.workers -= 1;
            return;
        };
        drop(queue);
        ping();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc::channel, time::Duration};

    #[test]
    fn a_refresh_replaces_waiting_pings_without_starting_more_workers() {
        let list = Pings::default();
        let (started, events) = channel();
        let next = || events.recv_timeout(Duration::from_secs(5)).unwrap();
        let mut gates = Vec::new();
        for _ in 0..3 {
            let (release, wait) = channel();
            let started = started.clone();
            submit(&list, move || {
                started.send("active").unwrap();
                let _ = wait.recv();
            })
            .unwrap();
            gates.push(release);
            assert_eq!(next(), "active");
        }
        let stale = started.clone();
        submit(&list, move || stale.send("stale").unwrap()).unwrap();
        let refreshed = Pings::default();
        submit(&refreshed, move || started.send("new").unwrap()).unwrap();
        assert!(events.try_recv().is_err());
        gates[0].send(()).unwrap();
        assert_eq!(next(), "new");
    }
}
