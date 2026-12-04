//! System-level metrics collection using Windows APIs

use crate::perf::MetricsCollector;
use std::sync::Arc;

#[cfg(target_os = "windows")]
pub(crate) mod windows {
    use std::ffi::c_void;
    use std::mem;

    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    struct ThreadEntry32 {
        size: u32,
        usage: u32,
        thread_id: u32,
        owner_process_id: u32,
        base_priority: i32,
        delta_priority: i32,
        flags: u32,
    }

    impl FileTime {
        fn as_u64(&self) -> u64 {
            (u64::from(self.high) << 32) | u64::from(self.low)
        }
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetProcessTimes(
            handle: *mut c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn GetSystemTimes(idle: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> isize;
        fn Thread32First(snapshot: *mut c_void, entry: *mut ThreadEntry32) -> i32;
        fn Thread32Next(snapshot: *mut c_void, entry: *mut ThreadEntry32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    #[link(name = "psapi")]
    unsafe extern "system" {
        fn K32GetProcessMemoryInfo(
            handle: *mut c_void,
            counters: *mut ProcessMemoryCounters,
            size: u32,
        ) -> i32;
    }

    pub(crate) fn get_process_memory() -> Option<u64> {
        unsafe {
            let handle = GetCurrentProcess();
            let mut counters = ProcessMemoryCounters {
                cb: mem::size_of::<ProcessMemoryCounters>() as u32,
                page_fault_count: 0,
                peak_working_set_size: 0,
                working_set_size: 0,
                quota_peak_paged_pool_usage: 0,
                quota_paged_pool_usage: 0,
                quota_peak_non_paged_pool_usage: 0,
                quota_non_paged_pool_usage: 0,
                pagefile_usage: 0,
                peak_pagefile_usage: 0,
            };

            if K32GetProcessMemoryInfo(
                handle,
                &mut counters,
                mem::size_of::<ProcessMemoryCounters>() as u32,
            ) != 0
            {
                Some(counters.working_set_size as u64)
            } else {
                None
            }
        }
    }

    pub fn get_system_memory_info() -> Option<(u64, u64)> {
        unsafe {
            let mut status = MemoryStatusEx {
                length: mem::size_of::<MemoryStatusEx>() as u32,
                memory_load: 0,
                total_phys: 0,
                avail_phys: 0,
                total_page_file: 0,
                avail_page_file: 0,
                total_virtual: 0,
                avail_virtual: 0,
                avail_extended_virtual: 0,
            };

            if GlobalMemoryStatusEx(&mut status) != 0 {
                Some((
                    status.total_phys,
                    status.total_phys.saturating_sub(status.avail_phys),
                ))
            } else {
                None
            }
        }
    }

    pub fn get_cpu_times() -> Option<(u64, u64, u64, u64)> {
        unsafe {
            let handle = GetCurrentProcess();
            let mut creation = FileTime { low: 0, high: 0 };
            let mut exit = FileTime { low: 0, high: 0 };
            let mut kernel = FileTime { low: 0, high: 0 };
            let mut user = FileTime { low: 0, high: 0 };

            if GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) != 0 {
                let mut sys_idle = FileTime { low: 0, high: 0 };
                let mut sys_kernel = FileTime { low: 0, high: 0 };
                let mut sys_user = FileTime { low: 0, high: 0 };

                if GetSystemTimes(&mut sys_idle, &mut sys_kernel, &mut sys_user) != 0 {
                    Some((
                        kernel.as_u64() + user.as_u64(),
                        sys_kernel.as_u64() + sys_user.as_u64(),
                        sys_idle.as_u64(),
                        sys_kernel.as_u64(),
                    ))
                } else {
                    None
                }
            } else {
                None
            }
        }
    }

    /// Count the threads owned by this process. Toolhelp snapshots are the
    /// documented public way to enumerate threads without opening every thread
    /// handle; failure is reported as `None` rather than a fabricated CPU count.
    pub(crate) fn get_thread_count() -> Option<u32> {
        const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == 0 || snapshot == -1 {
            return None;
        }
        let snapshot = snapshot as *mut c_void;

        let process_id = std::process::id();
        let mut entry = ThreadEntry32 {
            size: mem::size_of::<ThreadEntry32>() as u32,
            usage: 0,
            thread_id: 0,
            owner_process_id: 0,
            base_priority: 0,
            delta_priority: 0,
            flags: 0,
        };
        let mut count = 0u32;
        let mut has_entry = unsafe { Thread32First(snapshot, &mut entry) } != 0;
        while has_entry {
            if entry.owner_process_id == process_id {
                count = count.saturating_add(1);
            }
            has_entry = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
        }
        unsafe {
            CloseHandle(snapshot);
        }
        (count > 0).then_some(count)
    }
}

#[cfg(not(target_os = "windows"))]
mod windows {
    pub fn get_process_memory() -> Option<u64> {
        None
    }
    pub fn get_system_memory_info() -> Option<(u64, u64)> {
        None
    }
    pub fn get_cpu_times() -> Option<(u64, u64, u64, u64)> {
        None
    }
    pub fn get_thread_count() -> Option<u32> {
        None
    }
}

/// Total physical memory, used to turn process working-set bytes into a real
/// percentage instead of assuming every host has exactly 16 GiB.
pub(crate) fn system_total_memory_bytes() -> Option<u64> {
    windows::get_system_memory_info().map(|(total, _used)| total)
}

/// Current thread count for the running process.
pub(crate) fn current_thread_count() -> Option<u32> {
    windows::get_thread_count()
}

fn process_cpu_percent(process_delta: u64, system_delta: u64) -> f64 {
    if system_delta == 0 {
        return 0.0;
    }
    (process_delta as f64 / system_delta as f64 * 100.0).clamp(0.0, 100.0)
}

/// System metrics collector that periodically updates metrics
pub struct SystemCollector {
    collector: MetricsCollector,
    last_cpu_times: Arc<parking_lot::Mutex<Option<(u64, u64)>>>,
}

impl SystemCollector {
    /// Create a new system collector
    pub fn new(collector: MetricsCollector) -> Self {
        Self {
            collector,
            last_cpu_times: Arc::new(parking_lot::Mutex::new(None)),
        }
    }

    /// Collect current system metrics and update the collector
    pub fn collect(&self) {
        // Memory collection
        if let Some(memory_bytes) = windows::get_process_memory() {
            self.collector.set_memory_bytes(memory_bytes);
        }
        if let Some(thread_count) = windows::get_thread_count() {
            self.collector.set_thread_count(thread_count);
        }

        // CPU collection
        if let Some((process_cpu, system_cpu, _idle, _kernel)) = windows::get_cpu_times() {
            let mut last = self.last_cpu_times.lock();

            if let Some((last_process, last_system)) = *last {
                let process_delta = process_cpu.saturating_sub(last_process);
                // GetSystemTimes reports kernel time inclusive of idle time, so
                // this total covers every logical processor whether idle or
                // busy. The ratio is therefore this process's share of total
                // machine CPU, not its share of only the busy time.
                let system_delta = system_cpu.saturating_sub(last_system);

                if system_delta > 0 {
                    self.collector
                        .set_cpu_usage(process_cpu_percent(process_delta, system_delta));
                }
            }

            *last = Some((process_cpu, system_cpu));
        }
    }

    /// Get the underlying metrics collector
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn metrics_collector(&self) -> &MetricsCollector {
        &self.collector
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_system_collector_creation() {
        let collector = MetricsCollector::new();
        let _system = SystemCollector::new(collector);
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn test_windows_memory_collection() {
        let memory = windows::get_process_memory();
        assert!(memory.is_some());
        assert!(memory.unwrap() > 0);
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn test_windows_cpu_collection() {
        let times = windows::get_cpu_times();
        assert!(times.is_some());
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn windows_thread_count_is_live_and_nonzero() {
        let count = windows::get_thread_count();
        assert!(count.is_some_and(|count| count > 0));
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn physical_memory_is_available_for_memory_percentages() {
        assert!(system_total_memory_bytes().is_some_and(|bytes| bytes > 0));
    }

    #[test]
    fn cpu_percentage_is_total_machine_share_not_busy_share() {
        // One fully busy logical processor out of eight is 12.5% of the
        // machine, not 100% of the time that happened to be busy.
        assert!((process_cpu_percent(10, 80) - 12.5).abs() < f64::EPSILON);
        assert_eq!(process_cpu_percent(0, 0), 0.0);
        assert_eq!(process_cpu_percent(100, 50), 100.0);
    }
}
