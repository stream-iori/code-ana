use libloading::Library;
use serde_json::{Value, json};
use std::{env, fs, mem::ManuallyDrop, path::PathBuf};

type Analyze = unsafe extern "C" fn(*const u8, u64) -> u64;
type Read = unsafe extern "C" fn(u64, u64, *mut u8, u64) -> i64;
type Close = unsafe extern "C" fn(u64) -> i32;

fn run(args: &[String]) {
    // SAFETY: the harness supplies the built probe. Pin its Go runtime until process exit.
    let library = ManuallyDrop::new(unsafe { Library::new(&args[1]).unwrap() });
    // SAFETY: the C signatures match probe.h. ABI 1 is checked before resolving
    // the session functions and the library stays loaded for every call.
    let (analyze, read, close) = unsafe {
        let version = library
            .get::<unsafe extern "C" fn() -> u32>(b"codeana_ts_probe_abi_version")
            .unwrap();
        assert_eq!(version(), 1);
        (
            *library.get::<Analyze>(b"codeana_ts_probe_analyze").unwrap(),
            *library.get::<Read>(b"codeana_ts_probe_read").unwrap(),
            *library.get::<Close>(b"codeana_ts_probe_close").unwrap(),
        )
    };
    let fixture = PathBuf::from(&args[2]);
    let expected: Value =
        serde_json::from_slice(&fs::read(fixture.join("expected.json")).unwrap()).unwrap();
    let mut files = serde_json::Map::new();
    let capture_dir = PathBuf::from(&args[3]);
    fs::create_dir(&capture_dir).unwrap();
    for name in ["a.ts", "b.ts"] {
        let path = capture_dir.join(name);
        fs::copy(fixture.join(name), &path).unwrap();
        files.insert(
            format!("/src/{name}"),
            json!(fs::read_to_string(&path).unwrap()),
        );
        fs::write(&path, "changed after capture").unwrap();
        fs::remove_file(path).unwrap();
    }
    let mut input = serde_json::to_vec(&json!({"files": files})).unwrap();
    // SAFETY: the ABI defines a null pointer as invalid input and rejects it before access.
    unsafe {
        assert_eq!(analyze(std::ptr::null(), 0), 0);
        assert_eq!(analyze(std::ptr::null(), 1), 0);
    }
    let submit = |bytes: &[u8]| {
        // SAFETY: the probe copies the exact borrowed slice during this call.
        unsafe { analyze(bytes.as_ptr(), bytes.len() as u64) }
    };
    let mut oversized = vec![0u8; (1 << 20) + 1];
    assert_eq!(submit(&oversized), 0);
    for bad in [b"".as_slice(), b"bad json", b"{}", b"{\"files\":{}}"] {
        assert_eq!(submit(bad), 0);
    }
    let handle = submit(&input);
    assert_ne!(handle, 0);
    input.fill(0xaa);
    let mut output = Vec::new();
    loop {
        // A single byte of capacity with canaries on both sides.
        let mut buffer = [0x5a, 0, 0xa5];
        // SAFETY: the middle byte is writable and the handle remains open throughout the loop.
        let count = unsafe { read(handle, output.len() as u64, buffer.as_mut_ptr().add(1), 1) };
        assert_eq!(buffer[0], 0x5a);
        assert_eq!(buffer[2], 0xa5);
        assert!((0..=1).contains(&count));
        if count == 0 {
            break;
        }
        output.push(buffer[1]);
        assert!(output.len() <= 1 << 20);
    }
    let actual: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(actual, expected);
    let mut buffer = [0u8; 128];
    // SAFETY: each capacity fits its writable allocation. The probe ABI rejects
    // null output and unknown, closed or out-of-range IDs before accessing memory.
    unsafe {
        assert_eq!(
            read(handle, 0, buffer.as_mut_ptr(), 128),
            128.min(output.len()) as i64
        );
        assert_eq!(read(handle, u64::MAX, buffer.as_mut_ptr(), 1), -1);
        assert_eq!(read(handle, 0, std::ptr::null_mut(), 1), -1);
        assert_eq!(read(handle, 0, buffer.as_mut_ptr(), 0), -1);
        assert_eq!(
            read(handle, 0, oversized.as_mut_ptr(), oversized.len() as u64),
            -1
        );
        assert_eq!(read(handle, output.len() as u64, buffer.as_mut_ptr(), 1), 0);
        assert_eq!(close(handle), 0);
        assert_eq!(close(handle), -1);
        assert_eq!(read(handle, 0, buffer.as_mut_ptr(), 1), -1);
        assert_eq!(close(u64::MAX), -1);
        assert_eq!(read(u64::MAX, 0, buffer.as_mut_ptr(), 1), -1);
    }
    fs::remove_dir(capture_dir).unwrap();
    println!("probe semantic and ABI checks passed");
    if args.get(4).is_some_and(|v| v == "wait-signal") {
        use std::io::Write;
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }
}

fn main() {
    let args: Vec<_> = env::args().collect();
    assert!(
        args.len() >= 4,
        "LIB FIXTURE NEW_CAPTURE_DIR [thread|wait-signal]"
    );
    if args.get(4).is_some_and(|v| v == "thread") {
        std::thread::spawn(move || run(&args)).join().unwrap();
    } else {
        run(&args);
    }
}
