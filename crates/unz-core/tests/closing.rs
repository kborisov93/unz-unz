//! Closing the program while threads still work. In a file of its own, so in a
//! process of its own: `no_more_writing` is for good.

use std::sync::mpsc::channel;
use std::thread;
use std::time::Duration;

use unz_core::library::{no_more_writing, writing};

#[test]
fn a_write_in_progress_ends_and_no_other_starts() {
    let (started, wait_started) = channel();
    let (done, is_done) = channel();
    thread::spawn(move || {
        let _writing = writing();
        started.send(()).unwrap();
        thread::sleep(Duration::from_millis(200)); // half the file is written...
        done.send(()).unwrap();
    });
    wait_started.recv().unwrap();
    no_more_writing();
    is_done.try_recv().expect("the write was cut off");

    let (wrote, has_written) = channel();
    thread::spawn(move || {
        let _writing = writing();
        let _ = wrote.send(());
    });
    assert!(has_written.recv_timeout(Duration::from_millis(200)).is_err());
}
