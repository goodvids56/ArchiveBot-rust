//! Host facts for pipeline reports: memory, disk, load and names.

use std::ffi::{CStr, CString};
use std::path::Path;

/// Memory use: (percent used, bytes available), as psutil computes them.
pub fn memory() -> Option<(f64, u64)> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let field = |name: &str| -> Option<u64> {
        let line = text.lines().find(|l| l.starts_with(name))?;
        let kb: u64 = line[name.len()..]
            .trim()
            .trim_end_matches("kB")
            .trim()
            .parse()
            .ok()?;
        Some(kb * 1024)
    };
    let total = field("MemTotal:")?;
    let available = field("MemAvailable:")
        .or_else(|| Some(field("MemFree:")? + field("Cached:")? + field("Buffers:")?))?;
    let percent = if total == 0 {
        0.0
    } else {
        round1((total.saturating_sub(available)) as f64 / total as f64 * 100.0)
    };
    Some((percent, available))
}

/// Disk use of the filesystem holding `path`: (percent used, bytes free),
/// as psutil computes them.
pub fn disk(path: &Path) -> Option<(f64, u64)> {
    let c = CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid C string and `st` a valid out-pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let frsize = st.f_frsize as u64;
    let total = st.f_blocks as u64 * frsize;
    let free = st.f_bavail as u64 * frsize;
    let used = total.saturating_sub(st.f_bfree as u64 * frsize);
    let denom = used + free;
    let percent = if denom == 0 {
        0.0
    } else {
        round1(used as f64 / denom as f64 * 100.0)
    };
    Some((percent, free))
}

pub fn load_average() -> [f64; 3] {
    let mut l = [0.0f64; 3];
    // SAFETY: `l` has room for three samples.
    unsafe { libc::getloadavg(l.as_mut_ptr(), 3) };
    l
}

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is writable for its full length.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return "localhost".into();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// The fully qualified domain name, like Python's `socket.getfqdn()`.
pub fn fqdn() -> String {
    let host = hostname();
    let Ok(c) = CString::new(host.clone()) else {
        return host;
    };
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_flags = libc::AI_CANONNAME;
    let mut res: *mut libc::addrinfo = std::ptr::null_mut();
    // SAFETY: valid arguments; `res` is freed below.
    let rc = unsafe { libc::getaddrinfo(c.as_ptr(), std::ptr::null(), &hints, &mut res) };
    if rc != 0 || res.is_null() {
        return host;
    }
    // SAFETY: `res` is a valid list returned by getaddrinfo.
    unsafe {
        let canon = (*res).ai_canonname;
        let name = if canon.is_null() {
            host.clone()
        } else {
            CStr::from_ptr(canon).to_string_lossy().into_owned()
        };
        libc::freeaddrinfo(res);
        name
    }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_facts_are_available() {
        let (pct, avail) = memory().unwrap();
        assert!((0.0..=100.0).contains(&pct) && avail > 0);
        let (pct, _) = disk(Path::new("/")).unwrap();
        assert!((0.0..=100.0).contains(&pct));
        assert!(!hostname().is_empty());
        assert!(!fqdn().is_empty());
    }
}
