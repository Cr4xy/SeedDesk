//! Safe, optional access to a graphics driver's management counters.
//!
//! Linux's ordinary DRM files are the Task Manager's first source. Some
//! drivers deliberately expose their machine and per-process counters only
//! through a userspace management library, though. This tiny crate contains
//! that library's unsafe ABI boundary so the Task Manager executable can keep
//! forbidding unsafe code. The library is loaded at runtime, every device is
//! addressed by its PCI slot, and absence or an unsupported query is simply
//! no reading.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr;

use libloading::Library;

const LIBRARY: &str = "libnvidia-ml.so.1";
const SUCCESS: i32 = 0;
const NOT_FOUND: i32 = 6;
const INSUFFICIENT_SIZE: i32 = 7;
const MAX_PROCESSES: u32 = 4096;
const NAME_BYTES: usize = 256;
const UNAVAILABLE_MEMORY: u64 = u64::MAX;

type Device = *mut c_void;
type Init = unsafe extern "C" fn() -> i32;
type Shutdown = unsafe extern "C" fn() -> i32;
type DeviceByPci = unsafe extern "C" fn(*const c_char, *mut Device) -> i32;
type DeviceName = unsafe extern "C" fn(Device, *mut c_char, u32) -> i32;
type DeviceUtilization = unsafe extern "C" fn(Device, *mut RawUtilization) -> i32;
type DeviceMemory = unsafe extern "C" fn(Device, *mut RawMemory) -> i32;
type RunningProcesses = unsafe extern "C" fn(Device, *mut u32, *mut RawProcessInfo) -> i32;
type ProcessUtilization =
    unsafe extern "C" fn(Device, *mut RawProcessUtilization, *mut u32, u64) -> i32;

/// Dedicated graphics memory reported by a management driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    pub total: u64,
    pub used: u64,
}

/// One process's whole-percent share of the selected adapter's execution
/// engine, normalized to a fraction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProcessLoad {
    pub pid: u32,
    pub load: f64,
}

/// One process's current allocation in dedicated graphics memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessMemory {
    pub pid: u32,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    pub name: Option<String>,
    pub load: Option<f64>,
    pub memory: Option<Memory>,
    /// `None` means this query is unsupported. An empty vector means it is
    /// supported and no process used the engine during this sample.
    pub process_load: Option<Vec<ProcessLoad>>,
    /// `None` means this query is unsupported. An empty vector means it is
    /// supported and no process currently owns dedicated memory.
    pub process_memory: Option<Vec<ProcessMemory>>,
}

/// Dynamically loaded GPU management provider. Construction fails quietly when the library or
/// driver is unavailable so callers fall back to kernel interfaces.
pub struct Probe {
    library: Library,
    last_process_sample: HashMap<String, u64>,
}

impl Probe {
    #[must_use]
    pub fn new() -> Option<Self> {
        // SAFETY: Loading a library can run its initializers. This is the
        // driver's installed management library with a fixed soname, and no
        // symbol is trusted until its exact stable C signature is requested.
        let library = unsafe { Library::new(LIBRARY) }.ok()?;
        // SAFETY: `nvmlInit_v2` has had this no-argument ABI since NVML added
        // the versioned initializer. Keeping `library` alive keeps the pointer
        // valid through the call.
        let init = unsafe { *library.get::<Init>(b"nvmlInit_v2\0").ok()? };
        // SAFETY: The function pointer came from the matching symbol above.
        if unsafe { init() } != SUCCESS {
            return None;
        }
        Some(Self {
            library,
            last_process_sample: HashMap::new(),
        })
    }

    /// Reads the adapter at kernel PCI address slot. Returns None if the provider does not own that
    /// slot; unsupported counters inside an owned adapter remain None in the Reading.
    pub fn read(&mut self, slot: &str) -> Option<Reading> {
        let slot_name = CString::new(slot).ok()?;
        let device_by_pci = self.function::<DeviceByPci>(b"nvmlDeviceGetHandleByPciBusId_v2\0")?;
        let mut device = ptr::null_mut();
        // SAFETY: Both pointers refer to live, correctly sized values and the
        // function pointer was resolved with its documented C signature.
        if unsafe { device_by_pci(slot_name.as_ptr(), &mut device) } != SUCCESS || device.is_null()
        {
            return None;
        }

        let name = self.device_name(device);
        let load = self.device_load(device);
        let memory = self.device_memory(device);
        let process_load = self.process_load(device, slot);
        let process_memory = self.process_memory(device);
        Some(Reading {
            name,
            load,
            memory,
            process_load,
            process_memory,
        })
    }

    fn function<T: Copy>(&self, name: &[u8]) -> Option<T> {
        // SAFETY: Each call site supplies the stable C function-pointer type
        // belonging to this exact symbol. The copied pointer cannot outlive
        // `self`, which owns the loaded library.
        unsafe { self.library.get::<T>(name).ok().map(|symbol| *symbol) }
    }

    fn device_name(&self, device: Device) -> Option<String> {
        let function = self.function::<DeviceName>(b"nvmlDeviceGetName\0")?;
        let mut bytes = vec![0_u8; NAME_BYTES];
        // SAFETY: `bytes` is writable for the stated length and the device was
        // returned by this initialized library.
        if unsafe {
            function(
                device,
                bytes.as_mut_ptr().cast::<c_char>(),
                u32::try_from(bytes.len()).unwrap_or(u32::MAX),
            )
        } != SUCCESS
        {
            return None;
        }
        name_from_buffer(&bytes)
    }

    fn device_load(&self, device: Device) -> Option<f64> {
        let function = self.function::<DeviceUtilization>(b"nvmlDeviceGetUtilizationRates\0")?;
        let mut utilization = RawUtilization::default();
        // SAFETY: The output points to the documented structure and the
        // device belongs to this initialized library.
        if unsafe { function(device, &mut utilization) } != SUCCESS || utilization.gpu > 100 {
            return None;
        }
        Some(f64::from(utilization.gpu) / 100.0)
    }

    fn device_memory(&self, device: Device) -> Option<Memory> {
        let function = self.function::<DeviceMemory>(b"nvmlDeviceGetMemoryInfo\0")?;
        let mut memory = RawMemory::default();
        // SAFETY: The output points to the documented structure and the
        // device belongs to this initialized library.
        if unsafe { function(device, &mut memory) } != SUCCESS
            || memory.total == 0
            || memory.used > memory.total
        {
            return None;
        }
        Some(Memory {
            total: memory.total,
            used: memory.used,
        })
    }

    fn process_load(&mut self, device: Device, slot: &str) -> Option<Vec<ProcessLoad>> {
        let function = self.function::<ProcessUtilization>(b"nvmlDeviceGetProcessUtilization\0")?;
        let last_seen = self.last_process_sample.get(slot).copied().unwrap_or(0);
        let samples = read_process_utilization(function, device, last_seen)?;
        if let Some(newest) = samples.iter().map(|sample| sample.timestamp).max() {
            self.last_process_sample.insert(slot.to_owned(), newest);
        }
        Some(normalize_process_load(&samples))
    }

    fn process_memory(&self, device: Device) -> Option<Vec<ProcessMemory>> {
        // Require _v3 symbols; older entry points use a smaller nvmlProcessInfo_t layout.
        let graphics =
            self.function::<RunningProcesses>(b"nvmlDeviceGetGraphicsRunningProcesses_v3\0")?;
        let compute =
            self.function::<RunningProcesses>(b"nvmlDeviceGetComputeRunningProcesses_v3\0")?;
        let graphics = read_running_processes(graphics, device)?;
        let compute = read_running_processes(compute, device)?;
        Some(normalize_process_memory(graphics.iter().chain(&compute)))
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        if let Some(shutdown) = self.function::<Shutdown>(b"nvmlShutdown\0") {
            // SAFETY: The matching library was successfully initialized by
            // this value and remains loaded until after `drop` returns.
            let _ = unsafe { shutdown() };
        }
    }
}

fn read_running_processes(
    function: RunningProcesses,
    device: Device,
) -> Option<Vec<RawProcessInfo>> {
    let mut count = 0_u32;
    // SAFETY: A null output with a zero count is the documented size query.
    let result = unsafe { function(device, &mut count, ptr::null_mut()) };
    if result == NOT_FOUND || (result == SUCCESS && count == 0) {
        return Some(Vec::new());
    }
    if !matches!(result, SUCCESS | INSUFFICIENT_SIZE) || count > MAX_PROCESSES {
        return None;
    }
    for _ in 0..2 {
        let capacity = count;
        let mut processes = vec![RawProcessInfo::default(); capacity as usize];
        // SAFETY: The vector is writable for `count` complete ABI structures.
        let result = unsafe { function(device, &mut count, processes.as_mut_ptr()) };
        if result == SUCCESS {
            if count > capacity {
                return None;
            }
            processes.truncate(count as usize);
            return Some(processes);
        }
        if result != INSUFFICIENT_SIZE || count > MAX_PROCESSES {
            return None;
        }
    }
    None
}

fn read_process_utilization(
    function: ProcessUtilization,
    device: Device,
    last_seen: u64,
) -> Option<Vec<RawProcessUtilization>> {
    let mut count = 0_u32;
    // SAFETY: A null output with a zero count is the documented size query.
    let result = unsafe { function(device, ptr::null_mut(), &mut count, last_seen) };
    if result == NOT_FOUND || (result == SUCCESS && count == 0) {
        return Some(Vec::new());
    }
    if !matches!(result, SUCCESS | INSUFFICIENT_SIZE) || count > MAX_PROCESSES {
        return None;
    }
    for _ in 0..2 {
        let capacity = count;
        let mut samples = vec![RawProcessUtilization::default(); capacity as usize];
        // SAFETY: The vector is writable for `count` complete ABI structures.
        let result = unsafe { function(device, samples.as_mut_ptr(), &mut count, last_seen) };
        if result == SUCCESS {
            if count > capacity {
                return None;
            }
            samples.truncate(count as usize);
            return Some(samples);
        }
        if result != INSUFFICIENT_SIZE || count > MAX_PROCESSES {
            return None;
        }
    }
    None
}

fn normalize_process_load(samples: &[RawProcessUtilization]) -> Vec<ProcessLoad> {
    let mut newest = BTreeMap::<u32, RawProcessUtilization>::new();
    for sample in samples
        .iter()
        .copied()
        .filter(|sample| sample.pid > 0 && sample.sm_util <= 100)
    {
        let replace = newest
            .get(&sample.pid)
            .is_none_or(|earlier| sample.timestamp >= earlier.timestamp);
        if replace {
            newest.insert(sample.pid, sample);
        }
    }
    newest
        .into_values()
        .map(|sample| ProcessLoad {
            pid: sample.pid,
            load: f64::from(sample.sm_util) / 100.0,
        })
        .collect()
}

fn normalize_process_memory<'a>(
    processes: impl Iterator<Item = &'a RawProcessInfo>,
) -> Vec<ProcessMemory> {
    let mut memory = BTreeMap::<u32, u64>::new();
    for process in
        processes.filter(|process| process.pid > 0 && process.used_gpu_memory != UNAVAILABLE_MEMORY)
    {
        memory
            .entry(process.pid)
            .and_modify(|earlier| *earlier = (*earlier).max(process.used_gpu_memory))
            .or_insert(process.used_gpu_memory);
    }
    memory
        .into_iter()
        .map(|(pid, bytes)| ProcessMemory { pid, bytes })
        .collect()
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct RawUtilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct RawMemory {
    total: u64,
    free: u64,
    used: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct RawProcessInfo {
    pid: u32,
    used_gpu_memory: u64,
    gpu_instance_id: u32,
    compute_instance_id: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct RawProcessUtilization {
    pid: u32,
    timestamp: u64,
    sm_util: u32,
    memory_util: u32,
    encoder_util: u32,
    decoder_util: u32,
}

/// Reads a NUL-terminated name from a driver buffer. The provider may fill the whole buffer without
/// a terminator, so termination is checked and an unterminated buffer is treated as missing.
fn name_from_buffer(bytes: &[u8]) -> Option<String> {
    let text = CStr::from_bytes_until_nul(bytes)
        .ok()?
        .to_string_lossy()
        .chars()
        .map(|character| {
            if character.is_control() {
                '�'
            } else {
                character
            }
        })
        .collect::<String>();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::{
        name_from_buffer, normalize_process_load, normalize_process_memory, ProcessLoad,
        ProcessMemory, RawProcessInfo, RawProcessUtilization, NAME_BYTES, UNAVAILABLE_MEMORY,
    };

    #[test]
    fn a_name_is_read_to_its_terminator_and_an_unterminated_one_is_missing() {
        let mut bytes = vec![0_u8; NAME_BYTES];
        bytes[..13].copy_from_slice(b"NVIDIA L4\0xxx");
        assert_eq!(name_from_buffer(&bytes).as_deref(), Some("NVIDIA L4"));
        assert_eq!(
            name_from_buffer(b"tab\there\0").as_deref(),
            Some("tab\u{fffd}here")
        );
        // A provider that filled every byte left no end to read up to.
        assert_eq!(name_from_buffer(&[b'x'; NAME_BYTES]), None);
        assert_eq!(name_from_buffer(&[0; NAME_BYTES]), None);
    }

    #[test]
    fn the_newest_valid_utilization_sample_wins_for_each_process() {
        let samples = [
            RawProcessUtilization {
                pid: 40,
                timestamp: 100,
                sm_util: 80,
                ..RawProcessUtilization::default()
            },
            RawProcessUtilization {
                pid: 40,
                timestamp: 101,
                sm_util: 25,
                ..RawProcessUtilization::default()
            },
            RawProcessUtilization {
                pid: 50,
                timestamp: 101,
                sm_util: 101,
                ..RawProcessUtilization::default()
            },
            RawProcessUtilization {
                pid: 60,
                timestamp: 101,
                sm_util: 0,
                ..RawProcessUtilization::default()
            },
        ];
        assert_eq!(
            normalize_process_load(&samples),
            vec![
                ProcessLoad {
                    pid: 40,
                    load: 0.25,
                },
                ProcessLoad { pid: 60, load: 0.0 },
            ]
        );
    }

    #[test]
    fn graphics_and_compute_lists_do_not_double_count_one_process() {
        let graphics = [RawProcessInfo {
            pid: 40,
            used_gpu_memory: 300,
            ..RawProcessInfo::default()
        }];
        let compute = [
            RawProcessInfo {
                pid: 40,
                used_gpu_memory: 300,
                ..RawProcessInfo::default()
            },
            RawProcessInfo {
                pid: 50,
                used_gpu_memory: 700,
                ..RawProcessInfo::default()
            },
            RawProcessInfo {
                pid: 60,
                used_gpu_memory: UNAVAILABLE_MEMORY,
                ..RawProcessInfo::default()
            },
        ];
        assert_eq!(
            normalize_process_memory(graphics.iter().chain(&compute)),
            vec![
                ProcessMemory {
                    pid: 40,
                    bytes: 300,
                },
                ProcessMemory {
                    pid: 50,
                    bytes: 700,
                },
            ]
        );
    }

    #[test]
    fn the_c_structures_keep_the_documented_64_bit_layout() {
        assert_eq!(std::mem::size_of::<RawProcessInfo>(), 24);
        assert_eq!(std::mem::size_of::<RawProcessUtilization>(), 32);
    }
}
