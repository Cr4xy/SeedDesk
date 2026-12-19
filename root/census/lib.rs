//! Dependency-free native `/proc` process I/O and block-I/O delay census.
//!
//! Loaded in-process by `root/privileged_service/operations/census/__init__.py`
//! inside the hardened `seeddesk-privileged-io.service` unit. Uses direct
//! Linux syscalls (`openat`, `openat2` with `RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH`,
//! `getdents64`, `read`, `close`) with zero external crate dependencies.

use std::ffi::{c_char, c_int, c_long, c_void};

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("seeddesk-root-census supports x86_64 and aarch64 Linux");

const O_RDONLY: c_int = 0;
const O_NONBLOCK: c_int = 0o4000;
const O_CLOEXEC: c_int = 0x80000;
const O_PATH: c_int = 0x200000;
const O_DIRECTORY: c_int = if cfg!(target_arch = "aarch64") {
    0x4000
} else {
    0x10000
};
const O_NOFOLLOW: c_int = if cfg!(target_arch = "aarch64") {
    0x8000
} else {
    0x20000
};

const RESOLVE_NO_SYMLINKS: u64 = 0x04;
const RESOLVE_BENEATH: u64 = 0x08;
const SYS_OPENAT2: c_long = 437;
const SYS_GETDENTS64: c_long = if cfg!(target_arch = "x86_64") {
    217
} else {
    61
};
const DT_LNK: u8 = 10;
const EINTR: c_int = 4;

const MAX_PROCESSES: usize = 16_384;
const MAX_DOCUMENT: usize = 8 * 1024 * 1024;
const MAX_KERNEL_DOCUMENT: usize = 65_536;
const STACK_READ_SIZE: usize = 4096;

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

unsafe extern "C" {
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn openat(dirfd: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn syscall(num: c_long, ...) -> c_long;
    fn __errno_location() -> *mut c_int;
}

struct OwnedFd(c_int);

impl OwnedFd {
    fn open_dir(path: *const c_char, flags: c_int) -> Option<Self> {
        let fd = unsafe { open(path, flags) };
        (fd >= 0).then_some(Self(fd))
    }

    fn open_at(dirfd: c_int, path: *const c_char, flags: c_int) -> Option<Self> {
        let fd = unsafe { openat(dirfd, path, flags) };
        (fd >= 0).then_some(Self(fd))
    }

    fn open_at2(dirfd: c_int, path: *const c_char, how: &OpenHow) -> Option<Self> {
        let fd = unsafe {
            syscall(
                SYS_OPENAT2,
                dirfd,
                path,
                how as *const OpenHow,
                std::mem::size_of::<OpenHow>(),
            )
        } as c_int;
        (fd >= 0).then_some(Self(fd))
    }

    fn raw(&self) -> c_int {
        self.0
    }
}

impl Drop for OwnedFd {
    fn drop(&mut self) {
        unsafe {
            close(self.0);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessSample {
    pid: u32,
    start_ticks: u64,
    read_bytes: u64,
    write_bytes: u64,
    cancelled_write_bytes: u64,
    blkio_delay_ticks: u64,
}

#[inline]
fn last_errno() -> c_int {
    unsafe { *__errno_location() }
}

fn read_once(fd: c_int, buf: &mut [u8]) -> Option<usize> {
    loop {
        let n = unsafe { read(fd, buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
        if n >= 0 {
            return Some(n as usize);
        }
        if last_errno() != EINTR {
            return None;
        }
    }
}

fn read_fd_bounded<'a>(
    fd: c_int,
    stack_buf: &'a mut [u8; STACK_READ_SIZE],
    overflow: &'a mut Vec<u8>,
) -> Option<&'a [u8]> {
    let n = read_once(fd, stack_buf)?;
    if n < stack_buf.len() {
        return Some(&stack_buf[..n]);
    }
    overflow.clear();
    overflow.extend_from_slice(&stack_buf[..n]);
    loop {
        let cur = overflow.len();
        if cur > MAX_KERNEL_DOCUMENT {
            return None;
        }
        let want = (MAX_KERNEL_DOCUMENT + 1) - cur;
        overflow.resize(cur + want, 0);
        let m = read_once(fd, &mut overflow[cur..])?;
        overflow.truncate(cur + m);
        if m == 0 {
            return (overflow.len() <= MAX_KERNEL_DOCUMENT).then_some(overflow.as_slice());
        }
    }
}

fn read_at<'a>(
    dirfd: c_int,
    name: *const c_char,
    stack_buf: &'a mut [u8; STACK_READ_SIZE],
    overflow: &'a mut Vec<u8>,
) -> Option<&'a [u8]> {
    let fd = OwnedFd::open_at(dirfd, name, O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK)?;
    read_fd_bounded(fd.raw(), stack_buf, overflow)
}

fn read_openat2<'a>(
    dirfd: c_int,
    path: *const c_char,
    stack_buf: &'a mut [u8; STACK_READ_SIZE],
    overflow: &'a mut Vec<u8>,
) -> Option<&'a [u8]> {
    let how = OpenHow {
        flags: (O_RDONLY | O_CLOEXEC | O_NONBLOCK) as u64,
        mode: 0,
        resolve: RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH,
    };
    let fd = OwnedFd::open_at2(dirfd, path, &how)?;
    read_fd_bounded(fd.raw(), stack_buf, overflow)
}

#[inline]
fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while let Some(&b) = bytes.first() {
        if b.is_ascii_whitespace() {
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    while let Some(&b) = bytes.last() {
        if b.is_ascii_whitespace() {
            bytes = &bytes[..bytes.len() - 1];
        } else {
            break;
        }
    }
    bytes
}

#[inline]
fn parse_u64_saturating(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() {
        return None;
    }
    let mut value = 0u64;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value.saturating_mul(10).saturating_add(u64::from(b - b'0'));
    }
    Some(value)
}

/// Parse `(start_ticks, num_threads, delayacct_blkio_ticks)` from a Linux
/// `/proc/<pid>/stat` or `/proc/<pid>/task/<tid>/stat` document.
///
/// Field indices after the last `')'` (where field 0 is process `state`):
/// - `17`: `num_threads` (proc(5) field 20)
/// - `19`: `starttime` (proc(5) field 22)
/// - `39`: `delayacct_blkio_ticks` (proc(5) field 42; 0 when omitted)
fn parse_stat(data: &[u8]) -> Option<(u64, u64, u64)> {
    let rparen = data.iter().rposition(|&b| b == b')')?;
    let rest = &data[rparen + 1..];
    let mut field_index = 0usize;
    let mut num_threads = 0u64;
    let mut start_ticks = 0u64;
    let mut delay_ticks = 0u64;
    let mut i = 0usize;
    while i < rest.len() {
        while i < rest.len() && rest[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= rest.len() {
            break;
        }
        let begin = i;
        while i < rest.len() && !rest[i].is_ascii_whitespace() {
            i += 1;
        }
        let token = &rest[begin..i];
        match field_index {
            17 => num_threads = parse_u64_saturating(token).unwrap_or(0),
            19 => start_ticks = parse_u64_saturating(token)?,
            39 => {
                delay_ticks = parse_u64_saturating(token)?;
                return Some((start_ticks, num_threads, delay_ticks));
            }
            _ => {}
        }
        field_index += 1;
    }
    if field_index <= 19 {
        return None;
    }
    Some((start_ticks, num_threads, delay_ticks))
}

fn parse_io(data: &[u8]) -> (u64, u64, u64) {
    let mut read_bytes = 0u64;
    let mut write_bytes = 0u64;
    let mut cancelled_write_bytes = 0u64;
    for line in data.split(|&b| b == b'\n') {
        if let Some(rest) = line.strip_prefix(b"read_bytes:") {
            if let Some(value) = parse_u64_saturating(trim_ascii(rest)) {
                read_bytes = value;
            }
        } else if let Some(rest) = line.strip_prefix(b"write_bytes:") {
            if let Some(value) = parse_u64_saturating(trim_ascii(rest)) {
                write_bytes = value;
            }
        } else if let Some(rest) = line.strip_prefix(b"cancelled_write_bytes:")
            && let Some(value) = parse_u64_saturating(trim_ascii(rest))
        {
            cancelled_write_bytes = value;
        }
    }
    (read_bytes, write_bytes, cancelled_write_bytes)
}

fn for_each_dirent(dirfd: c_int, dbuf: &mut [u8], mut f: impl FnMut(&[u8], u8) -> bool) {
    loop {
        let n = unsafe { syscall(SYS_GETDENTS64, dirfd, dbuf.as_mut_ptr(), dbuf.len()) };
        if n < 0 {
            if last_errno() == EINTR {
                continue;
            }
            break;
        }
        if n == 0 {
            break;
        }
        let n = n as usize;
        let mut off = 0usize;
        while off + 19 <= n {
            let reclen = u16::from_ne_bytes([dbuf[off + 16], dbuf[off + 17]]) as usize;
            if reclen < 19 || off + reclen > n {
                return;
            }
            let dtype = dbuf[off + 18];
            let name_start = off + 19;
            let mut name_end = name_start;
            while name_end < off + reclen && dbuf[name_end] != 0 {
                name_end += 1;
            }
            let name = &dbuf[name_start..name_end];
            if name != b"." && name != b".." && !f(name, dtype) {
                return;
            }
            off += reclen;
        }
    }
}

#[inline]
fn push_u64(out: &mut Vec<u8>, mut value: u64) {
    if value == 0 {
        out.push(b'0');
        return;
    }
    let mut digits = [0u8; 20];
    let mut index = digits.len();
    while value > 0 {
        index -= 1;
        digits[index] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    out.extend_from_slice(&digits[index..]);
}

fn format_document(
    sampled_monotonic_ns: u64,
    delay_accounting: bool,
    clock_ticks_per_second: u64,
    samples: &[ProcessSample],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len().saturating_mul(132).saturating_add(160));
    out.extend_from_slice(b"{\"schema\":1,\"sampled_monotonic_ns\":");
    push_u64(&mut out, sampled_monotonic_ns);
    out.extend_from_slice(b",\"available\":true,\"delay_accounting\":");
    out.extend_from_slice(if delay_accounting { b"true" } else { b"false" });
    out.extend_from_slice(b",\"clock_ticks_per_second\":");
    push_u64(&mut out, clock_ticks_per_second);
    out.extend_from_slice(b",\"processes\":[");
    for (index, sample) in samples.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        out.extend_from_slice(b"{\"pid\":");
        push_u64(&mut out, u64::from(sample.pid));
        out.extend_from_slice(b",\"start_ticks\":");
        push_u64(&mut out, sample.start_ticks);
        out.extend_from_slice(b",\"read_bytes\":");
        push_u64(&mut out, sample.read_bytes);
        out.extend_from_slice(b",\"write_bytes\":");
        push_u64(&mut out, sample.write_bytes);
        out.extend_from_slice(b",\"cancelled_write_bytes\":");
        push_u64(&mut out, sample.cancelled_write_bytes);
        out.extend_from_slice(b",\"blkio_delay_ticks\":");
        push_u64(&mut out, sample.blkio_delay_ticks);
        out.push(b'}');
    }
    out.extend_from_slice(b"]}");
    out
}

fn collect_census_with(
    root_path: *const c_char,
    sampled_monotonic_ns: u64,
    clock_ticks_per_second: u64,
    max_processes: usize,
    mut before_confirm: impl FnMut(u32),
) -> Option<Vec<u8>> {
    if root_path.is_null() || clock_ticks_per_second == 0 {
        return None;
    }
    let root_fd = OwnedFd::open_dir(root_path, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW)?;
    let mut stack_buf = [0u8; STACK_READ_SIZE];
    let mut overflow = Vec::new();
    let mut root_dents = [0u8; 16_384];
    let mut task_dents = [0u8; 16_384];

    let delay_on = read_openat2(
        root_fd.raw(),
        c"sys/kernel/task_delayacct".as_ptr(),
        &mut stack_buf,
        &mut overflow,
    )
    .is_some_and(|bytes| trim_ascii(bytes) == b"1");

    let mut samples = Vec::with_capacity(512.min(max_processes));
    let mut pid_path = [0u8; 16];
    let mut task_stat_path = [0u8; 32];

    for_each_dirent(root_fd.raw(), &mut root_dents, |name, dtype| {
        if samples.len() >= max_processes {
            return false;
        }
        if dtype == DT_LNK || name.is_empty() || name.len() > 10 {
            return true;
        }
        let Some(pid_u64) = parse_u64_saturating(name) else {
            return true;
        };
        if pid_u64 == 0 || pid_u64 >= (1u64 << 31) {
            return true;
        }
        let pid = pid_u64 as u32;
        pid_path[..name.len()].copy_from_slice(name);
        pid_path[name.len()] = 0;

        let Some(dir_fd) = OwnedFd::open_at(
            root_fd.raw(),
            pid_path.as_ptr().cast::<c_char>(),
            O_PATH | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW,
        ) else {
            return true;
        };

        let Some((start_ticks, num_threads, leader_delay)) = read_at(
            dir_fd.raw(),
            c"stat".as_ptr(),
            &mut stack_buf,
            &mut overflow,
        )
        .and_then(parse_stat) else {
            return true;
        };

        let (read_bytes, write_bytes, cancelled_write_bytes) =
            read_at(dir_fd.raw(), c"io".as_ptr(), &mut stack_buf, &mut overflow)
                .map_or((0, 0, 0), parse_io);

        let mut delay = 0u64;
        if delay_on {
            if num_threads == 1 {
                delay = leader_delay;
            } else if let Some(tasks_fd) = OwnedFd::open_at(
                dir_fd.raw(),
                c"task".as_ptr(),
                O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW,
            ) {
                for_each_dirent(tasks_fd.raw(), &mut task_dents, |tid, tid_dtype| {
                    if tid_dtype == DT_LNK || tid.is_empty() || tid.len() > 10 {
                        return true;
                    }
                    if !tid.iter().all(u8::is_ascii_digit) {
                        return true;
                    }
                    if tid == name {
                        delay = delay.saturating_add(leader_delay);
                        return true;
                    }
                    task_stat_path[..tid.len()].copy_from_slice(tid);
                    task_stat_path[tid.len()..tid.len() + 6].copy_from_slice(b"/stat\0");
                    if let Some((_, _, thread_delay)) = read_openat2(
                        tasks_fd.raw(),
                        task_stat_path.as_ptr().cast::<c_char>(),
                        &mut stack_buf,
                        &mut overflow,
                    )
                    .and_then(parse_stat)
                    {
                        delay = delay.saturating_add(thread_delay);
                    }
                    true
                });
            }
        }

        if read_bytes == 0 && write_bytes == 0 && delay == 0 {
            return true;
        }

        before_confirm(pid);

        // Guard against PID reuse between the initial stat read and I/O or task reads.
        let Some((confirmed_start, _, _)) = read_at(
            dir_fd.raw(),
            c"stat".as_ptr(),
            &mut stack_buf,
            &mut overflow,
        )
        .and_then(parse_stat) else {
            return true;
        };
        if confirmed_start != start_ticks {
            return true;
        }

        samples.push(ProcessSample {
            pid,
            start_ticks,
            read_bytes,
            write_bytes,
            cancelled_write_bytes,
            blkio_delay_ticks: delay,
        });
        samples.len() < max_processes
    });

    samples.sort_unstable_by_key(|sample| sample.pid);
    Some(format_document(
        sampled_monotonic_ns,
        delay_on,
        clock_ticks_per_second,
        &samples,
    ))
}

fn copy_bounded_output(
    document: &[u8],
    out_buf: *mut u8,
    out_cap: usize,
    max_document: usize,
) -> isize {
    if document.len() > max_document {
        return -3;
    }
    if document.len() > out_cap {
        return -2;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(document.as_ptr(), out_buf, document.len());
    }
    document.len() as isize
}

/// Scan `root_path` and write schema-1 content-free census JSON into `out_buf`.
///
/// Returns:
/// - `>= 0`: bytes written to `out_buf`.
/// - `-1`: invalid input or unreadable proc root.
/// - `-2`: `out_buf` capacity is smaller than the document (`<= MAX_DOCUMENT`).
/// - `-3`: document exceeds `MAX_DOCUMENT`.
///
/// # Safety
/// `root_path` must be a valid NUL-terminated C string, and `out_buf` must be
/// valid for writes of `out_cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn seeddesk_census_json(
    root_path: *const c_char,
    sampled_monotonic_ns: u64,
    clock_ticks_per_second: u64,
    out_buf: *mut u8,
    out_cap: usize,
) -> isize {
    if out_buf.is_null() {
        return -1;
    }
    let Some(document) = collect_census_with(
        root_path,
        sampled_monotonic_ns,
        clock_ticks_per_second,
        MAX_PROCESSES,
        |_| {},
    ) else {
        return -1;
    };
    copy_bounded_output(&document, out_buf, out_cap, MAX_DOCUMENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    fn write_file(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        seeddesk_root_atomic_file::write(path, text).unwrap();
    }

    fn stat_line(pid: u32, start: u64, num_threads: u64, delay: u64) -> String {
        let mut fields = vec!["0".to_string(); 50];
        fields[0] = "S".to_string();
        fields[17] = num_threads.to_string();
        fields[19] = start.to_string();
        fields[39] = delay.to_string();
        format!("{pid} (worker (io) x) {}\n", fields.join(" "))
    }

    fn call_census(root: &Path) -> serde_json::Value {
        let path = CString::new(root.to_str().unwrap()).unwrap();
        let mut buf = vec![0u8; 256 * 1024];
        let written = unsafe {
            seeddesk_census_json(path.as_ptr(), 123_456_789, 100, buf.as_mut_ptr(), buf.len())
        };
        assert!(written > 0, "unexpected census return code: {written}");
        serde_json::from_slice(&buf[..written as usize]).unwrap()
    }

    #[test]
    fn linux_uapi_constants_match_libc() {
        assert_eq!(O_RDONLY, libc::O_RDONLY);
        assert_eq!(O_NONBLOCK, libc::O_NONBLOCK);
        assert_eq!(O_CLOEXEC, libc::O_CLOEXEC);
        assert_eq!(O_PATH, libc::O_PATH);
        assert_eq!(O_DIRECTORY, libc::O_DIRECTORY);
        assert_eq!(O_NOFOLLOW, libc::O_NOFOLLOW);
        assert_eq!(DT_LNK, libc::DT_LNK);
        assert_eq!(EINTR, libc::EINTR);
        assert_eq!(SYS_GETDENTS64, libc::SYS_getdents64);
        assert_eq!(SYS_OPENAT2, libc::SYS_openat2);
    }

    #[test]
    fn single_threaded_fast_path_and_multi_threaded_leader_skip() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("sys/kernel/task_delayacct"), "1\n");

        // Single-threaded process: num_threads == 1 uses leader stat delay directly
        // without opening task/. Verify both when task/ is absent and when task/
        // holds a conflicting value that must not be read.
        write_file(&root.join("10/stat"), &stat_line(10, 500, 1, 19));
        write_file(
            &root.join("10/io"),
            "rchar: 999\nread_bytes: 128\nwrite_bytes: 256\ncancelled_write_bytes: 64\n",
        );

        write_file(&root.join("11/stat"), &stat_line(11, 501, 1, 7));
        write_file(&root.join("11/task/11/stat"), &stat_line(11, 501, 1, 999));

        // Multi-threaded process: leader tid == pid reuses leader_delay (no re-read
        // of task/<pid>/stat), while worker tids are summed via openat2.
        write_file(&root.join("20/stat"), &stat_line(20, 600, 3, 10));
        write_file(
            &root.join("20/io"),
            "read_bytes: 1024\nwrite_bytes: 0\ncancelled_write_bytes: 0\n",
        );
        // Decoy value in task/20/stat proves the leader tid reuses leader_delay.
        write_file(&root.join("20/task/20/stat"), &stat_line(20, 600, 3, 9999));
        write_file(&root.join("20/task/2001/stat"), &stat_line(2001, 600, 3, 4));
        write_file(&root.join("20/task/2002/stat"), &stat_line(2002, 600, 3, 6));

        // Idle process (0 read, 0 write, 0 delay) is omitted.
        write_file(&root.join("30/stat"), &stat_line(30, 700, 1, 0));
        write_file(
            &root.join("30/io"),
            "read_bytes: 0\nwrite_bytes: 0\ncancelled_write_bytes: 0\n",
        );

        // Process with missing io still emits when worker blkio_delay_ticks > 0.
        write_file(&root.join("40/stat"), &stat_line(40, 800, 2, 0));
        write_file(&root.join("40/task/40/stat"), &stat_line(40, 800, 2, 0));
        write_file(&root.join("40/task/4001/stat"), &stat_line(4001, 800, 2, 5));

        // Short stat without field 42 still parses start_ticks and defaults delay to 0.
        let mut short_fields = vec!["0".to_string(); 25];
        short_fields[0] = "S".to_string();
        short_fields[17] = "1".to_string();
        short_fields[19] = "900".to_string();
        write_file(
            &root.join("50/stat"),
            &format!("50 (short) {}\n", short_fields.join(" ")),
        );
        write_file(&root.join("50/io"), "write_bytes: 512\n");

        let doc = call_census(root);
        assert_eq!(doc["schema"], 1);
        assert_eq!(doc["sampled_monotonic_ns"], 123_456_789);
        assert_eq!(doc["available"], true);
        assert_eq!(doc["delay_accounting"], true);
        assert_eq!(doc["clock_ticks_per_second"], 100);
        assert_eq!(
            doc["processes"],
            serde_json::json!([
                {"pid": 10, "start_ticks": 500, "read_bytes": 128, "write_bytes": 256, "cancelled_write_bytes": 64, "blkio_delay_ticks": 19},
                {"pid": 11, "start_ticks": 501, "read_bytes": 0, "write_bytes": 0, "cancelled_write_bytes": 0, "blkio_delay_ticks": 7},
                {"pid": 20, "start_ticks": 600, "read_bytes": 1024, "write_bytes": 0, "cancelled_write_bytes": 0, "blkio_delay_ticks": 20},
                {"pid": 40, "start_ticks": 800, "read_bytes": 0, "write_bytes": 0, "cancelled_write_bytes": 0, "blkio_delay_ticks": 5},
                {"pid": 50, "start_ticks": 900, "read_bytes": 0, "write_bytes": 512, "cancelled_write_bytes": 0, "blkio_delay_ticks": 0},
            ])
        );
    }

    #[test]
    fn delay_accounting_disabled_skips_task_tree_and_zeroes_delay() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("sys/kernel/task_delayacct"), "0\n");

        write_file(&root.join("10/stat"), &stat_line(10, 500, 1, 99));
        write_file(&root.join("10/io"), "read_bytes: 4096\nwrite_bytes: 0\n");
        write_file(&root.join("20/stat"), &stat_line(20, 600, 2, 50));
        write_file(
            &root.join("20/task/2001/stat"),
            &stat_line(2001, 600, 2, 80),
        );

        let doc = call_census(root);
        assert_eq!(doc["delay_accounting"], false);
        assert_eq!(
            doc["processes"],
            serde_json::json!([
                {"pid": 10, "start_ticks": 500, "read_bytes": 4096, "write_bytes": 0, "cancelled_write_bytes": 0, "blkio_delay_ticks": 0},
            ])
        );
    }

    #[test]
    fn refuses_symlinks_at_every_proc_level() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let outside = dir.path().join("outside");
        write_file(&outside.join("secret_stat"), &stat_line(99, 999, 1, 42));
        write_file(&outside.join("secret_io"), "read_bytes: 99999\n");
        write_file(&outside.join("delayacct"), "1\n");
        write_file(&outside.join("proc_dir/stat"), &stat_line(10, 100, 1, 50));
        write_file(&outside.join("proc_dir/io"), "read_bytes: 555\n");
        write_file(&outside.join("tid_dir/stat"), &stat_line(5001, 500, 2, 77));

        // 1. Symlinked task_delayacct must be refused (delay_accounting = false).
        fs::create_dir_all(root.join("sys/kernel")).unwrap();
        symlink(
            outside.join("delayacct"),
            root.join("sys/kernel/task_delayacct"),
        )
        .unwrap();
        write_file(&root.join("5/stat"), &stat_line(5, 50, 1, 12));
        write_file(&root.join("5/io"), "read_bytes: 1\n");
        let doc = call_census(root);
        assert_eq!(doc["delay_accounting"], false);
        assert_eq!(doc["processes"][0]["blkio_delay_ticks"], 0);

        // Replace with real task_delayacct = 1 for the remaining symlink tests.
        fs::remove_file(root.join("sys/kernel/task_delayacct")).unwrap();
        write_file(&root.join("sys/kernel/task_delayacct"), "1\n");

        // 2. Symlinked /proc/<pid> directory is refused.
        symlink(outside.join("proc_dir"), root.join("10")).unwrap();

        // 3. Symlinked /proc/<pid>/stat is refused.
        fs::create_dir_all(root.join("11")).unwrap();
        symlink(outside.join("secret_stat"), root.join("11/stat")).unwrap();
        write_file(&root.join("11/io"), "read_bytes: 123\n");

        // 4. Symlinked /proc/<pid>/io is ignored (contributes 0 bytes, not secret_io).
        write_file(&root.join("12/stat"), &stat_line(12, 120, 1, 3));
        symlink(outside.join("secret_io"), root.join("12/io")).unwrap();

        // 5. Symlinked /proc/<pid>/task directory is refused.
        write_file(&root.join("13/stat"), &stat_line(13, 130, 2, 0));
        write_file(&root.join("13/io"), "read_bytes: 1\n");
        symlink(&outside, root.join("13/task")).unwrap();

        // 6. Symlinked /proc/<pid>/task/<tid> and /proc/<pid>/task/<tid>/stat are refused.
        write_file(&root.join("14/stat"), &stat_line(14, 140, 3, 2));
        write_file(&root.join("14/task/14/stat"), &stat_line(14, 140, 3, 2));
        symlink(outside.join("tid_dir"), root.join("14/task/5001")).unwrap();
        fs::create_dir_all(root.join("14/task/5002")).unwrap();
        symlink(outside.join("secret_stat"), root.join("14/task/5002/stat")).unwrap();

        // 7. Symlinked root itself returns -1.
        let link_root = dir.path().join("proc-link");
        symlink(root, &link_root).unwrap();
        let link_c = CString::new(link_root.to_str().unwrap()).unwrap();
        let mut buf = [0u8; 4096];
        let rc =
            unsafe { seeddesk_census_json(link_c.as_ptr(), 1, 100, buf.as_mut_ptr(), buf.len()) };
        assert_eq!(rc, -1);

        let doc = call_census(root);
        assert_eq!(doc["delay_accounting"], true);
        assert_eq!(
            doc["processes"],
            serde_json::json!([
                {"pid": 5, "start_ticks": 50, "read_bytes": 1, "write_bytes": 0, "cancelled_write_bytes": 0, "blkio_delay_ticks": 12},
                {"pid": 12, "start_ticks": 120, "read_bytes": 0, "write_bytes": 0, "cancelled_write_bytes": 0, "blkio_delay_ticks": 3},
                {"pid": 13, "start_ticks": 130, "read_bytes": 1, "write_bytes": 0, "cancelled_write_bytes": 0, "blkio_delay_ticks": 0},
                {"pid": 14, "start_ticks": 140, "read_bytes": 0, "write_bytes": 0, "cancelled_write_bytes": 0, "blkio_delay_ticks": 2},
            ])
        );
    }

    #[test]
    fn saturates_u64_counters_handles_overflow_read_and_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("sys/kernel/task_delayacct"), "1\n");

        write_file(&root.join("10/stat"), &stat_line(10, 777, 2, u64::MAX));
        write_file(
            &root.join("10/io"),
            "read_bytes: 999999999999999999999999999999\nwrite_bytes: 2\ncancelled_write_bytes: 999999999999999999999999999999\n",
        );
        write_file(
            &root.join("10/task/10/stat"),
            &stat_line(10, 777, 2, u64::MAX),
        );
        write_file(
            &root.join("10/task/1001/stat"),
            &stat_line(1001, 777, 2, 10),
        );

        // Large-but-valid stat (> 4096 bytes stack buffer, <= 65536 limit) succeeds via overflow buffer.
        let large_stat = format!(
            "15 ({}) {}",
            "a".repeat(8_000),
            &stat_line(15, 778, 1, 9)[18..]
        );
        write_file(&root.join("15/stat"), &large_stat);
        write_file(&root.join("15/io"), "read_bytes: 64\n");

        // Oversized stat (> 65536 bytes) is rejected cleanly.
        let oversized = format!(
            "20 ({}) {}",
            "x".repeat(70_000),
            &stat_line(20, 888, 1, 5)[18..]
        );
        write_file(&root.join("20/stat"), &oversized);
        write_file(&root.join("20/io"), "read_bytes: 100\n");

        let doc = call_census(root);
        assert_eq!(
            doc["processes"],
            serde_json::json!([
                {
                    "pid": 10,
                    "start_ticks": 777,
                    "read_bytes": u64::MAX,
                    "write_bytes": 2,
                    "cancelled_write_bytes": u64::MAX,
                    "blkio_delay_ticks": u64::MAX,
                },
                {
                    "pid": 15,
                    "start_ticks": 778,
                    "read_bytes": 64,
                    "write_bytes": 0,
                    "cancelled_write_bytes": 0,
                    "blkio_delay_ticks": 9,
                },
            ])
        );

        // Buffer smaller than output returns -2; output exceeding max_document returns -3.
        let path = CString::new(root.to_str().unwrap()).unwrap();
        let mut tiny = [0u8; 16];
        let rc =
            unsafe { seeddesk_census_json(path.as_ptr(), 1, 100, tiny.as_mut_ptr(), tiny.len()) };
        assert_eq!(rc, -2);
        assert_eq!(copy_bounded_output(b"12345", tiny.as_mut_ptr(), 16, 4), -3);

        // Bounded MAX_PROCESSES stops after the requested cap.
        write_file(&root.join("30/stat"), &stat_line(30, 779, 1, 1));
        let capped = collect_census_with(path.as_ptr(), 1, 100, 2, |_| {}).unwrap();
        let capped_doc: serde_json::Value = serde_json::from_slice(&capped).unwrap();
        assert_eq!(capped_doc["processes"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn drops_entry_when_start_ticks_changes_before_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("sys/kernel/task_delayacct"), "1\n");
        write_file(&root.join("10/stat"), &stat_line(10, 1000, 1, 15));
        write_file(&root.join("10/io"), "read_bytes: 4096\n");
        write_file(&root.join("20/stat"), &stat_line(20, 2000, 1, 8));
        write_file(&root.join("20/io"), "write_bytes: 512\n");

        let path = CString::new(root.to_str().unwrap()).unwrap();
        let bytes = collect_census_with(path.as_ptr(), 99, 100, MAX_PROCESSES, |pid| {
            if pid == 10 {
                // Simulate PID reuse atomically replacing /proc/10/stat with new start_ticks.
                write_file(&root.join("10/stat"), &stat_line(10, 9999, 1, 15));
            }
        })
        .unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            doc["processes"],
            serde_json::json!([
                {"pid": 20, "start_ticks": 2000, "read_bytes": 0, "write_bytes": 512, "cancelled_write_bytes": 0, "blkio_delay_ticks": 8},
            ])
        );
    }

    #[test]
    fn python_census_module_matches_native_abi_and_frames_output() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_file(&root.join("sys/kernel/task_delayacct"), "1\n");
        write_file(&root.join("10/stat"), &stat_line(10, 777, 1, 13));
        write_file(
            &root.join("10/io"),
            "read_bytes: 100\nwrite_bytes: 200\ncancelled_write_bytes: 50\n",
        );
        write_file(&root.join("20/stat"), &stat_line(20, 888, 2, 4));
        write_file(&root.join("20/task/20/stat"), &stat_line(20, 888, 2, 4));
        write_file(&root.join("20/task/2001/stat"), &stat_line(2001, 888, 2, 9));

        let path = CString::new(root.to_str().unwrap()).unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let written = unsafe {
            seeddesk_census_json(path.as_ptr(), 123_456_789, 100, buf.as_mut_ptr(), buf.len())
        };
        assert!(written > 0, "seeddesk_census_json returned {written}");
        let native_json = std::str::from_utf8(&buf[..written as usize]).unwrap();

        let root_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let script = r#"
import ctypes, os, struct, sys
from pathlib import Path
from types import SimpleNamespace
sys.path.insert(0, sys.argv[1])
native_bytes = sys.argv[2].encode("utf-8")
from privileged_service import core
from privileged_service.operations import census as census_module
assert census_module.LIBRARY == Path("/usr/lib/seeddesk/privileged-census.so")

recorded = {}
class FakeFn:
    def __init__(self):
        self.argtypes = None
        self.restype = None
    def __call__(self, root_bytes, sampled_ns, clk, buf, cap):
        recorded["call"] = (root_bytes, sampled_ns, clk, cap)
        assert self.argtypes == [ctypes.c_char_p, ctypes.c_uint64, ctypes.c_uint64, ctypes.c_char_p, ctypes.c_size_t], self.argtypes
        assert self.restype is ctypes.c_ssize_t, self.restype
        if cap < len(native_bytes):
            return -2
        ctypes.memmove(buf, native_bytes, len(native_bytes))
        return len(native_bytes)

class FakeCDLL:
    def __init__(self, path):
        recorded["path"] = path
        self.seeddesk_census_json = FakeFn()

census_module._LOADED = None
real_cdll = ctypes.CDLL
ctypes.CDLL = FakeCDLL
try:
    doc = census_module.census(Path("/proc"))
    assert recorded["path"] == os.fspath(census_module.LIBRARY)
    assert recorded["call"][0] == b"/proc" and recorded["call"][3] == census_module.INITIAL_BUFFER_BYTES
    assert doc["schema"] == 1 and doc["available"] is True and doc["delay_accounting"] is True
    assert doc["sampled_monotonic_ns"] == 123456789 and doc["clock_ticks_per_second"] == 100
    assert doc["processes"] == [
        {"pid": 10, "start_ticks": 777, "read_bytes": 100, "write_bytes": 200, "cancelled_write_bytes": 50, "blkio_delay_ticks": 13},
        {"pid": 20, "start_ticks": 888, "read_bytes": 0, "write_bytes": 0, "cancelled_write_bytes": 0, "blkio_delay_ticks": 13},
    ], doc
    raw = census_module.sample_bytes(Path("/proc"))
    assert raw == native_bytes
    outcome, framed = census_module.handle(SimpleNamespace(cached={4: raw}, deadline=core.Deadline()))
    assert outcome == core.APPLIED
    (length,) = struct.unpack("<I", framed[:4])
    assert length == len(raw) and framed[4:] == raw
finally:
    ctypes.CDLL = real_cdll
    census_module._LOADED = None
"#;
        let output = std::process::Command::new("/usr/bin/python3")
            .args(["-I", "-B", "-c", script])
            .arg(root_dir)
            .arg(native_json)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "python census ABI check failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
