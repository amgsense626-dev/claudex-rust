//! System-level metrics collection using Windows APIs

use std::sync::Arc;
use std::time::{Duration, Instant};
use crate::perf::MetricsCollector;

#[cfg(target_os = "windows")]
mod windows {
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

    impl FileTime {
        fn as_u64(&self) -> u64 {
            (u64::from(self.high) << 32) | u64::from(self.low)
        }
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetProcessTimes(
            handle: *mut c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn GetSystemTimes(
            idle: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    }

    #[link(name = "psapi")]
    extern "system" {
        fn K32GetProcessMemoryInfo(
            handle: *mut c_void,
            counters: *mut ProcessMemoryCounters,
            size: u32,
        ) -> i32;
    }

    pub fn get_process_memory() -> Option<u64> {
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
                Some((status.total_phys, status.total_phys - status.avail_phys))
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
}

/// System metrics collector that periodically updates metrics
pub struct SystemCollector {
    collector: MetricsCollector,
    last_cpu_times: Arc<parking_lot::Mutex<Option<(Instant, u64, u64)>>>,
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

        // CPU collection
        if let Some((process_cpu, system_cpu, _idle, _kernel)) = windows::get_cpu_times() {
            let now = Instant::now();
            let mut last = self.last_cpu_times.lock();

            if let Some((last_time, last_process, last_system)) = *last {
                let elapsed = now.duration_since(last_time).as_secs_f64();
                if elapsed > 0.0 {
                    let process_delta = process_cpu.saturating_sub(last_process);
                    let system_delta = system_cpu.saturating_sub(last_system);

                    if system_delta > 0 {
                        // Convert from 100ns units to percentage
                        let cpu_percent = (process_delta as f64 / system_delta as f64) * 100.0;
                        self.collector.set_cpu_usage(cpu_percent);
                    }
                }
            }

            *last = Some((now, process_cpu, system_cpu));
        }
    }

    /// Get the underlying metrics collector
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
}
