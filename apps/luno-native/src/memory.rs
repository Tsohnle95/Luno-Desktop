//! Process resident-memory reading for the budget gate (`--memory-report`).
//!
//! The cutover gate compares the release binary against the P0.4/P0.7 budgets,
//! so the number must come from the real process. macOS and Linux read it
//! natively; Windows returns `None` until the P5.2 port (documented rather than
//! guessed).

/// Resident set size in bytes, when the platform exposes it.
#[cfg(target_os = "macos")]
pub fn resident_bytes() -> Option<u64> {
    #[repr(C)]
    #[derive(Default)]
    struct TimeValue {
        seconds: i32,
        microseconds: i32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct MachTaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: TimeValue,
        system_time: TimeValue,
        policy: i32,
        suspend_count: i32,
    }
    extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(task: u32, flavor: u32, info: *mut i32, count: *mut u32) -> i32;
    }
    const MACH_TASK_BASIC_INFO: u32 = 20;
    let mut info = MachTaskBasicInfo::default();
    let mut count = (std::mem::size_of::<MachTaskBasicInfo>() / std::mem::size_of::<i32>()) as u32;
    // SAFETY: `info` is a correctly sized MACH_TASK_BASIC_INFO buffer and
    // `count` carries its length in 32-bit words, per the mach API contract.
    let result = unsafe { task_info(mach_task_self(), MACH_TASK_BASIC_INFO, &mut info as *mut _ as *mut i32, &mut count) };
    (result == 0 && info.resident_size > 0).then_some(info.resident_size)
}

#[cfg(target_os = "linux")]
pub fn resident_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let resident_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(resident_pages * 4096)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn resident_bytes() -> Option<u64> {
    None
}

pub fn megabytes(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resident_memory_is_readable_on_supported_hosts() {
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            let bytes = resident_bytes().expect("host exposes RSS");
            assert!(bytes > 1024 * 1024, "a running test binary uses more than 1 MiB");
            assert!(megabytes(bytes) > 1.0);
        }
    }
}
