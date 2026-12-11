use super::*;
use std::sync::mpsc;

/// A reader handing out whatever the test sends it, and blocking in
/// between: a transfer the test controls.
struct Gated(mpsc::Receiver<Vec<u8>>, Vec<u8>);

impl Read for Gated {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.1.is_empty() {
            match self.0.recv() {
                Ok(next) => self.1 = next,
                Err(_) => return Ok(0),
            }
        }
        let n = buf.len().min(self.1.len());
        buf[..n].copy_from_slice(&self.1[..n]);
        self.1.drain(..n);
        Ok(n)
    }
}

/// The point of it: the start of the file can be read while the rest
/// is still on its way.
#[test]
fn the_start_is_readable_before_the_transfer_ends() {
    let (send, gate) = mpsc::channel();
    let mut source = ReadAhead::spawn(Gated(gate, Vec::new()), None, 8).unwrap();
    send.send(b"head".to_vec()).unwrap();

    let mut head = [0_u8; 4];
    source.read_exact(&mut head).unwrap();
    assert_eq!(&head, b"head");

    send.send(b"tail".to_vec()).unwrap();
    drop(send);
    let mut rest = Vec::new();
    source.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"tail");
}

/// What a caller hands the transfer stays held until the transfer ends,
/// not until the source is dropped: a read stuck on a share outlives both
/// the source and whoever opened it, and a count of transfers alive must
/// see it.
#[test]
fn a_hold_lives_as_long_as_the_transfer() {
    /// [`Gated`], telling the test once it is inside its read.
    struct Entered(mpsc::Sender<()>, Gated);
    impl Read for Entered {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let _ = self.0.send(());
            self.1.read(buf)
        }
    }
    let (send, gate) = mpsc::channel();
    let (entered, inside) = mpsc::channel();
    let hold: Arc<dyn Send + Sync> = Arc::new(());
    let reader = Entered(entered, Gated(gate, Vec::new()));
    let source = ReadAhead::spawn_holding(reader, None, 8, Some(Arc::clone(&hold))).unwrap();
    inside
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the transfer reads");
    drop(source);
    // The transfer is still in its read: the hold is still there.
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(Arc::strong_count(&hold), 2);

    // The read returns, sees the source gone and stops, letting go.
    send.send(b"late".to_vec()).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while Arc::strong_count(&hold) > 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "the transfer kept the hold"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn a_seek_ahead_of_the_transfer_waits_for_the_bytes() {
    let (send, gate) = mpsc::channel();
    let mut source = ReadAhead::spawn(Gated(gate, Vec::new()), None, 10).unwrap();
    source.seek(SeekFrom::Start(6)).unwrap();
    let reader = std::thread::spawn(move || {
        let mut four = [0_u8; 4];
        source.read_exact(&mut four).unwrap();
        four
    });
    send.send(b"012345".to_vec()).unwrap();
    send.send(b"6789".to_vec()).unwrap();
    assert_eq!(&reader.join().unwrap(), b"6789");
}

#[test]
fn seeks_from_the_end_and_from_here_land_where_asked() {
    let mut source = ReadAhead::spawn(io::Cursor::new(b"0123456789".to_vec()), None, 10).unwrap();
    assert_eq!(source.seek(SeekFrom::End(-3)).unwrap(), 7);
    assert_eq!(source.seek(SeekFrom::Current(-2)).unwrap(), 5);
    let mut two = [0_u8; 2];
    source.read_exact(&mut two).unwrap();
    assert_eq!(&two, b"56");
    assert!(source.seek(SeekFrom::Current(-100)).is_err());
}

/// A read far ahead of the transfer (an index at the end of the file,
/// a seek into the middle) goes to the file at once rather than
/// waiting for everything before it.
#[test]
fn a_read_far_ahead_goes_to_the_file() {
    let data: Vec<u8> = (0..3 * NEAR as usize).map(|i| (i % 251) as u8).collect();
    let (_send, gate) = mpsc::channel::<Vec<u8>>();
    let direct: Box<dyn RandomAccess> = Box::new(io::Cursor::new(data.clone()));
    let mut source =
        ReadAhead::spawn(Gated(gate, Vec::new()), Some(direct), data.len() as u64).unwrap();

    // The transfer never delivers a byte, and the read still returns.
    source.seek(SeekFrom::End(-16)).unwrap();
    let mut tail = [0_u8; 16];
    source.read_exact(&mut tail).unwrap();
    assert_eq!(tail, data[data.len() - 16..]);
}

/// A transfer that fails gives what arrived, then the error rather
/// than a quiet end of file.
#[test]
fn a_failed_transfer_surfaces_after_what_arrived() {
    let mut source = ReadAhead::spawn(Failing(false), None, 6).unwrap();
    let mut three = [0_u8; 3];
    source.read_exact(&mut three).unwrap();
    assert_eq!(&three, b"abc");
    let err = source.read(&mut three).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
    assert!(err.to_string().contains("link dropped"));
}

/// With a second handle, a transfer that fails is not the end: the
/// rest is read from the file itself.
#[test]
fn a_failed_transfer_falls_back_to_the_file() {
    let direct: Box<dyn RandomAccess> = Box::new(io::Cursor::new(b"abcdef".to_vec()));
    let mut source = ReadAhead::spawn(Failing(false), Some(direct), 6).unwrap();
    let mut all = Vec::new();
    source.read_to_end(&mut all).unwrap();
    assert_eq!(all, b"abcdef");
}

/// Three bytes, then a dropped link.
struct Failing(bool);

impl Read for Failing {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if std::mem::replace(&mut self.0, true) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "link dropped",
            ));
        }
        buf[..3].copy_from_slice(b"abc");
        Ok(3)
    }
}

/// A read waiting on a dead link lets a Stop through, and so does every read
/// after it: the decoder takes its commands on the thread that reads, and may
/// read again before it gets to the command.
#[test]
fn a_starved_read_can_be_released_for_good() {
    let (send, gate) = mpsc::channel::<Vec<u8>>();
    let mut source = ReadAhead::spawn(Gated(gate, Vec::new()), None, 8).unwrap();
    let release = source.release_handle();
    assert!(release.is_alive());
    assert!(!release.is_starved(), "nothing is reading yet");
    let reader = std::thread::spawn(move || {
        let mut buf = [0_u8; 8];
        let first = source.read(&mut buf);
        let second = source.read(&mut buf);
        (first, second)
    });
    while !release.is_starved() {
        std::thread::yield_now();
    }
    release.release();
    let (first, second) = reader.join().unwrap();
    for read in [first, second] {
        let err = read.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
        assert_eq!(err.to_string(), READ_RELEASED);
    }
    // The transfer's thread holds the shared state until it sees the sender go.
    drop(send);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while release.is_alive() {
        assert!(
            std::time::Instant::now() < deadline,
            "the source never went"
        );
        std::thread::yield_now();
    }
}

/// What has arrived can still be read after a release.
#[test]
fn a_release_keeps_what_has_arrived() {
    let (send, gate) = mpsc::channel();
    let mut source = ReadAhead::spawn(Gated(gate, Vec::new()), None, 8).unwrap();
    let release = source.release_handle();
    send.send(b"data".to_vec()).unwrap();
    let mut buf = [0_u8; 4];
    source.read_exact(&mut buf).unwrap();
    release.release();
    let mut more = [0_u8; 1];
    assert_eq!(
        source.read(&mut more).unwrap_err().to_string(),
        READ_RELEASED
    );
    assert_eq!(&buf, b"data");
}
