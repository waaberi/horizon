//! Run by wasi.mjs in a browser. Exercise the actual WASI libc and Rust standard
//! library across dedicated workers, including a second mount of the save.
#[path = "../../crates/horizon-threads/src/wasi_allocator.rs"]
mod wasi_allocator;
#[path = "../../crates/horizon-threads/src/wasi_files.rs"]
mod wasi_files;

#[global_allocator]
static ALLOCATOR: wasi_allocator::WasiAllocator = wasi_allocator::WasiAllocator;

use std::{
    env, fs,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    thread,
    time::{Duration, Instant},
};

#[link(wasm_import_module = "horizon_files")]
unsafe extern "C" {
    fn read_asset(offset: usize, dest: *mut u8, len: usize);
}

#[link(wasm_import_module = "horizon_net")]
unsafe extern "C" {
    fn pack_open(url: *const u8, len: usize, timeout: u32, size: *mut i32) -> i32;
    fn receive(id: i32, buf: *mut u8, len: usize, timeout: u32) -> i32;
    fn close(id: i32);
}

fn server_pack(online: bool) {
    let mut size = -1;
    // SAFETY: the host reads the URL and writes the size before returning.
    let mut open = |url: &str| unsafe { pack_open(url.as_ptr(), url.len(), 5000, &mut size) };
    assert!(open("https://packs.test/unavailable.zip") < 0);
    if online {
        for status in [401, 413, 429, 502] {
            assert_eq!(open(&format!("https://packs.test/{status}")), -status);
        }
        let url = "https://packs.test/timeout";
        let mut unused = -1;
        // SAFETY: both arguments stay live through the simulated timeout.
        assert_eq!(
            unsafe { pack_open(url.as_ptr(), url.len(), 50, &mut unused) },
            -2
        );
    }
    let id = open("https://packs.test/game.zip");
    if !online {
        assert!(id < 0);
        return;
    }
    assert!(id > 0);
    assert_eq!(size, 8);
    let mut body = Vec::new();
    let mut buf = [0; 3];
    loop {
        // SAFETY: the host writes at most buf.len() bytes during the call.
        let n = unsafe { receive(id, buf.as_mut_ptr(), buf.len(), 5000) };
        assert!(n >= 0);
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n as usize]);
    }
    unsafe { close(id) };
    assert_eq!(body, b"PK\x03\x04test");
}

// Rust sends heap allocations between workers, including workers that have
// already exited. Resize live, distinct buffers across the small-block boundary.
fn worker_allocations() {
    let blocks: Vec<_> = (1..=128u8).map(|n| vec![n; n as usize]).collect();
    let blocks = thread::spawn(move || {
        let mut blocks = blocks;
        for bytes in &mut blocks {
            bytes.resize(1024, 0);
        }
        wasi_allocator::release();
        blocks
    })
    .join()
    .unwrap();
    for (i, mut bytes) in blocks.into_iter().enumerate() {
        assert!(bytes[i + 1..].iter().all(|&b| b == 0));
        bytes.truncate(i + 1);
        bytes.shrink_to_fit();
        assert!(bytes.iter().all(|&b| b == (i + 1) as u8));
        drop(bytes);
        let zeros = vec![0u8; i + 1];
        assert!(zeros.iter().all(|&b| b == 0));
    }
}

fn main() {
    env::set_current_dir("/game").unwrap();
    assert_eq!(env::current_dir().unwrap(), Path::new("/game"));
    assert_eq!(fs::read("/resources/test").unwrap(), b"asset");
    assert_eq!(fs::metadata("/resources/unused.ogg").unwrap().len(), 4);
    assert_eq!(fs::read("/resources/music.ogg").unwrap(), b"song");
    assert_eq!(fs::read("/resources/hit.ogg").unwrap(), b"hit");
    // Reject writes without trying to fetch an unavailable sound.
    for path in ["/resources/test", "/resources/unused.ogg"] {
        assert_eq!(
            fs::write(path, b"overwritten").unwrap_err().kind(),
            std::io::ErrorKind::ReadOnlyFilesystem
        );
    }
    let mode = env::args().nth(1).unwrap();
    server_pack(mode == "create");
    let backup = Path::new("backups/world.zip");
    if mode == "create" {
        worker_allocations();
        assert!(fs::read("/resources/retry.ogg").is_err());
        assert_eq!(fs::read("/resources/retry.ogg").unwrap(), b"full");
        assert!(wasi_files::download(Path::new("/resources/test")).is_err());
        fs::create_dir("screenshots").unwrap();
        fs::write("screenshots/test.png", vec![17; 100_001]).unwrap();
        wasi_files::download(Path::new("screenshots/test.png")).unwrap();
        // The offered image owns the bytes as they were at capture time.
        fs::write("screenshots/test.png", b"next image").unwrap();
        // A checkpoint while writing, then another after the writer fails
        // and closes the file, must both leave the partial ZIP unpublished.
        fs::create_dir("backups").unwrap();
        let mut archive = fs::File::create_new(backup).unwrap();
        archive.write_all(b"partial").unwrap();
        fs::File::open("backups").unwrap().sync_all().unwrap();
    }
    let original = Path::new("saves/Overworld ☁");
    let renamed = Path::new("saves/Renamed");
    if mode == "rename" {
        assert!(!backup.exists());
        assert_eq!(fs::read("options.txt").unwrap(), b"music:0.75");
        // A tutorial update in a running world must not force a disk sync
        // on close. The injected transaction failure belongs to the first
        // explicit sync, and closing the session must persist the retry.
        let lock = original.join("session.lock");
        let mut session = fs::File::create(&lock).unwrap();
        wasi_files::try_lock_session(&session).unwrap();
        let probe = fs::OpenOptions::new().write(true).open(&lock).unwrap();
        assert!(wasi_files::session_locked(&probe));
        assert_eq!(
            wasi_files::try_lock_session(&probe).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        drop(probe);
        session.write_all(b"locked").unwrap();
        fs::write("options.txt", "music:0.5").unwrap();
        assert_eq!(session.sync_all().unwrap_err().raw_os_error(), Some(29));
        drop(session);
        let probe = fs::OpenOptions::new().write(true).open(&lock).unwrap();
        assert!(!wasi_files::session_locked(&probe));
        drop(probe);
        fs::remove_file(lock).unwrap();
        // Move a closed world without first reading any of its regions.
        assert_eq!(
            original.join("region.mca").metadata().unwrap().len(),
            1_048_576
        );
        fs::rename(original, renamed).unwrap();
        return;
    }
    let world = if mode == "resume" { renamed } else { original };
    let level = world.join("level.dat");
    let region = world.join("region.mca");
    if mode == "resume" {
        assert!(!original.exists());
        assert_eq!(fs::read("options.txt").unwrap(), b"music:0.5");
        assert_eq!(fs::read(&level).unwrap(), b"new");
        assert_eq!(fs::read_dir(world).unwrap().count(), 2);
        let other = region.clone();
        let reader = thread::spawn(move || fs::read(other).unwrap());
        let bytes = fs::read(&region).unwrap();
        assert_eq!(reader.join().unwrap(), bytes);
        assert_eq!(bytes.len(), 1_048_576);
        assert_eq!(&bytes[8190..8196], b"header");
        assert_eq!(bytes[262144], 7);
        assert_eq!(&bytes[524286..524290], b"data");
        assert_eq!(&bytes[1048572..], b"\0\0\0\0");
        assert!(!Path::new("/tmp/high").exists());
        let mut save = fs::File::create(world.join("backup.dat")).unwrap();
        save.write_all(&bytes.repeat(3)).unwrap();
        save.sync_all().unwrap();
        assert_eq!(fs::read("/resources/unused.ogg").unwrap(), b"more");
        if env::var_os("TEST_HIGH_POINTERS").is_some() {
            // This group exceeds the media budget. Its open view survives
            // eviction and other variants can be reopened without the host.
            let mut track = fs::File::open("/resources/long.ogg").unwrap();
            drop(fs::File::open("/resources/long.ogg").unwrap());
            assert_eq!(fs::read("/resources/unused.ogg").unwrap(), b"more");
            let mut end = [0; 4];
            track.seek(SeekFrom::End(-4)).unwrap();
            track.read_exact(&mut end).unwrap();
            assert_eq!(&end, b"more");
            drop(track);

            // Another descriptor still references this region. Fill the cache
            // before replacing the file with one too large to keep at all.
            let mut held = fs::File::open(&region).unwrap();
            drop(fs::File::open(&region).unwrap());
            let large = vec![25; 20 << 20];
            fs::write("large.bin", &large[..16 << 20]).unwrap();
            fs::write("large.bin", &large).unwrap();
            assert_eq!(fs::read("large.bin").unwrap(), large);
            let mut tail = [0; 4];
            held.seek(SeekFrom::Start(524286)).unwrap();
            held.read_exact(&mut tail).unwrap();
            assert_eq!(&tail, b"data");
            drop(held);
            fs::rename("large.bin", "moved.bin").unwrap();
            assert_eq!(fs::read("moved.bin").unwrap(), large);
            assert_eq!(fs::read(region).unwrap(), bytes);
        }
        return;
    }

    fs::create_dir_all(world).unwrap();
    fs::write(&level, b"old").unwrap();
    let mut file = fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&region)
        .unwrap();
    file.write_all(&vec![7; 1_048_576]).unwrap();
    file.sync_data().unwrap();
    file.set_len(524290).unwrap();
    file.set_len(1048576).unwrap();
    file.sync_data().unwrap();
    let start = Instant::now();
    // Pass a live descriptor to another Rust thread. Worker-local descriptor
    // tables would make this return EBADF, or give each thread its own cursor.
    let mut file = thread::spawn(move || {
        let mut asset = [0; 5];
        // SAFETY: the supplied destination lives until the synchronous read returns.
        unsafe { read_asset(3, asset.as_mut_ptr(), asset.len()) };
        assert_eq!(&asset, b"asset");
        thread::sleep(Duration::from_millis(2));
        // This partial update spans two persisted pages.
        file.seek(SeekFrom::Start(524286)).unwrap();
        file.write_all(b"data").unwrap();
        file.sync_data().unwrap();
        file
    })
    .join()
    .unwrap();
    assert!(start.elapsed() >= Duration::from_millis(2));
    assert_eq!(file.stream_position().unwrap(), 524290);
    file.seek(SeekFrom::Start(8190)).unwrap();
    file.write_all(b"header").unwrap();
    file.sync_all().unwrap();

    let staged = world.join("level.dat_new");
    fs::write(&staged, b"new").unwrap();
    fs::rename(staged, level).unwrap();
    fs::File::open(world).unwrap().sync_all().unwrap();

    if env::var_os("TEST_HIGH_POINTERS").is_some() {
        use std::arch::wasm32::{memory_grow, memory_size};
        let pages = memory_size::<0>();
        assert_eq!(memory_grow::<0>(32769 - pages), pages);
        // SAFETY: memory_grow just added this zeroed page beyond 2 GiB.
        // Only this worker uses it, and all other game workers have joined.
        let data = unsafe { std::slice::from_raw_parts_mut(0x8000_0000 as *mut u8, 6) };
        file.seek(SeekFrom::Start(8190)).unwrap();
        file.read_exact(data).unwrap();
        assert_eq!(data, b"header");
        fs::write("/tmp/high", &*data).unwrap();
        assert_eq!(fs::read("/tmp/high").unwrap(), b"header");
        // SAFETY: the same live page, now read directly from the shared pack.
        unsafe { read_asset(0, data.as_mut_ptr(), 3) };
        assert_eq!(data, b"abcder");
    }
    // No explicit sync: settings are written with fs::write just before
    // the test reloads this page.
    fs::write("options.txt", "music:0.75").unwrap();
}
