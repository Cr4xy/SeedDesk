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
use std::time::{SystemTime, UNIX_EPOCH};

use libloading::Library;

const LIBRARY: &str = "libnvidia-ml.so.1";
const SUCCESS: i32 = 0;
const NOT_FOUND: i32 = 6;
const INSUFFICIENT_SIZE: i32 = 7;
const MAX_PROCESSES: u32 = 4096;
/// The driver keeps several samples a second of every process, so there are
/// many more of these than processes.
const MAX_SAMPLES: u32 = 16 * MAX_PROCESSES;
/// How long one reading's samples reach back when there is no earlier reading,
/// in the microseconds since the epoch the driver stamps them with.
const INTERVAL_US: u64 = 1_000_000;
/// The furthest back they reach after an earlier one that came late.
const LONGEST_INTERVAL_US: u64 = 2 * INTERVAL_US;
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

/// The library's entry points, each looked up once. One a driver lacks leaves
/// its counter without a reading.
struct Functions {
    shutdown: Option<Shutdown>,
    device_by_pci: DeviceByPci,
    name: Option<DeviceName>,
    utilization: Option<DeviceUtilization>,
    memory: Option<DeviceMemory>,
    process_utilization: Option<ProcessUtilization>,
    graphics_processes: Option<RunningProcesses>,
    compute_processes: Option<RunningProcesses>,
}

impl Functions {
    fn of(library: &Library) -> Option<Self> {
        Some(Self {
            shutdown: function(library, b"nvmlShutdown\0"),
            device_by_pci: function(library, b"nvmlDeviceGetHandleByPciBusId_v2\0")?,
            name: function(library, b"nvmlDeviceGetName\0"),
            utilization: function(library, b"nvmlDeviceGetUtilizationRates\0"),
            memory: function(library, b"nvmlDeviceGetMemoryInfo\0"),
            process_utilization: function(library, b"nvmlDeviceGetProcessUtilization\0"),
            // Require _v3 symbols; older entry points use a smaller nvmlProcessInfo_t layout.
            graphics_processes: function(library, b"nvmlDeviceGetGraphicsRunningProcesses_v3\0"),
            compute_processes: function(library, b"nvmlDeviceGetComputeRunningProcesses_v3\0"),
        })
    }
}

fn function<T: Copy>(library: &Library, name: &[u8]) -> Option<T> {
    // SAFETY: Each call site supplies the stable C function-pointer type
    // belonging to this exact symbol. The copied pointers stand in one
    // `Probe` with the loaded library, which is dropped after its last call.
    unsafe { library.get::<T>(name).ok().map(|symbol| *symbol) }
}

/// What is kept about one adapter from one reading to the next.
#[derive(Default)]
struct Known {
    name: Option<String>,
    /// The stamp of the newest utilization sample already counted.
    last_sample: Option<u64>,
}

/// Dynamically loaded GPU management provider. Construction fails quietly when the library or
/// driver is unavailable so callers fall back to kernel interfaces.
pub struct Probe {
    functions: Functions,
    known: HashMap<String, Known>,
    /// Holds the code `functions` points into; nothing but a test is without.
    _library: Option<Library>,
}

/// Whether this provider can have anything to say about the adapter whose
/// kernel `uevent` text this is. One whose maker and driver are known to be
/// another's is never asked about; one that does not say is.
#[must_use]
pub fn may_manage(uevent: &str) -> bool {
    uevent.lines().all(|line| match line.split_once('=') {
        Some(("DRIVER", driver)) => driver == "nvidia",
        Some(("PCI_ID", id)) => id
            .split_once(':')
            .is_none_or(|(vendor, _)| vendor.eq_ignore_ascii_case("10de")),
        _ => true,
    })
}

impl Probe {
    #[must_use]
    pub fn new() -> Option<Self> {
        // SAFETY: Loading a library can run its initializers. This is the
        // driver's installed management library with a fixed soname, and no
        // symbol is trusted until its exact stable C signature is requested.
        let library = unsafe { Library::new(LIBRARY) }.ok()?;
        let functions = Functions::of(&library)?;
        let init = function::<Init>(&library, b"nvmlInit_v2\0")?;
        // SAFETY: `nvmlInit_v2` has had this no-argument ABI since NVML added
        // the versioned initializer, and `library` is still loaded.
        if unsafe { init() } != SUCCESS {
            return None;
        }
        Some(Self {
            functions,
            known: HashMap::new(),
            _library: Some(library),
        })
    }

    /// Reads the adapter at kernel PCI address slot. Returns None if the provider does not own that
    /// slot; unsupported counters inside an owned adapter remain None in the Reading.
    pub fn read(&mut self, slot: &str) -> Option<Reading> {
        self.read_at(slot, now_us())
    }

    fn read_at(&mut self, slot: &str, now: u64) -> Option<Reading> {
        let Some(device) = self.device(slot) else {
            // Whatever stands there next is another adapter.
            self.known.remove(slot);
            return None;
        };
        let functions = &self.functions;
        let known = self.known.entry(slot.to_owned()).or_default();
        if known.name.is_none() {
            known.name = functions
                .name
                .and_then(|function| device_name(function, device));
        }
        Some(Reading {
            name: known.name.clone(),
            load: functions
                .utilization
                .and_then(|function| device_load(function, device)),
            memory: functions
                .memory
                .and_then(|function| device_memory(function, device)),
            process_load: functions
                .process_utilization
                .and_then(|function| process_load(function, device, &mut known.last_sample, now)),
            process_memory: functions
                .graphics_processes
                .zip(functions.compute_processes)
                .and_then(|(graphics, compute)| {
                    let graphics = read_running_processes(graphics, device)?;
                    let compute = read_running_processes(compute, device)?;
                    Some(normalize_process_memory(graphics.iter().chain(&compute)))
                }),
        })
    }

    fn device(&self, slot: &str) -> Option<Device> {
        let slot = CString::new(slot).ok()?;
        let mut device = ptr::null_mut();
        // SAFETY: Both pointers refer to live, correctly sized values and the
        // function pointer was resolved with its documented C signature.
        let result = unsafe { (self.functions.device_by_pci)(slot.as_ptr(), &mut device) };
        (result == SUCCESS && !device.is_null()).then_some(device)
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        if let Some(shutdown) = self.functions.shutdown {
            // SAFETY: The matching library was successfully initialized by
            // this value and remains loaded until after `drop` returns.
            let _ = unsafe { shutdown() };
        }
    }
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_micros()).unwrap_or(u64::MAX)
        })
}

fn device_name(function: DeviceName, device: Device) -> Option<String> {
    let mut bytes = vec![0_u8; NAME_BYTES];
    // SAFETY: `bytes` is writable for the stated length and the device was
    // returned by this initialized library.
    let result = unsafe {
        function(
            device,
            bytes.as_mut_ptr().cast::<c_char>(),
            u32::try_from(bytes.len()).unwrap_or(u32::MAX),
        )
    };
    if result != SUCCESS {
        return None;
    }
    name_from_buffer(&bytes)
}

fn device_load(function: DeviceUtilization, device: Device) -> Option<f64> {
    let mut utilization = RawUtilization::default();
    // SAFETY: The output points to the documented structure and the
    // device belongs to this initialized library.
    if unsafe { function(device, &mut utilization) } != SUCCESS || utilization.gpu > 100 {
        return None;
    }
    Some(f64::from(utilization.gpu) / 100.0)
}

fn device_memory(function: DeviceMemory, device: Device) -> Option<Memory> {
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

/// What each process used of the adapter since the reading before. `last` is
/// the newest sample that one counted: the driver keeps samples from long
/// before anybody asked, and they say nothing about now.
fn process_load(
    function: ProcessUtilization,
    device: Device,
    last: &mut Option<u64>,
    now: u64,
) -> Option<Vec<ProcessLoad>> {
    let since = match *last {
        Some(last) if last <= now => last.max(now.saturating_sub(LONGEST_INTERVAL_US)),
        // The first reading, or one after the clock was set back.
        _ => now.saturating_sub(INTERVAL_US),
    };
    let Some(mut samples) = read_process_utilization(function, device, since) else {
        // Asking for the same stretch again would fail the same way.
        *last = Some(now);
        return None;
    };
    // The driver leaves entries it did not fill, with any stamp at all.
    samples.retain(|sample| {
        sample.timestamp > since && sample.timestamp <= now.saturating_add(INTERVAL_US)
    });
    *last = Some(
        samples
            .iter()
            .map(|sample| sample.timestamp)
            .max()
            .unwrap_or(since),
    );
    Some(normalize_process_load(&samples))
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
        // The last of them ended since the size was asked for.
        if result == NOT_FOUND {
            return Some(Vec::new());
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
    if !matches!(result, SUCCESS | INSUFFICIENT_SIZE) || count > MAX_SAMPLES {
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
        // The last of them ended since the size was asked for.
        if result == NOT_FOUND {
            return Some(Vec::new());
        }
        if result != INSUFFICIENT_SIZE || count > MAX_SAMPLES {
            return None;
        }
    }
    None
}

/// Each process's mean over its samples: the driver takes several a second, and
/// the newest alone speaks for a few milliseconds of it.
fn normalize_process_load(samples: &[RawProcessUtilization]) -> Vec<ProcessLoad> {
    let mut totals = BTreeMap::<u32, (u64, u32)>::new();
    for sample in samples
        .iter()
        .filter(|sample| sample.pid > 0 && sample.sm_util <= 100)
    {
        let (total, count) = totals.entry(sample.pid).or_default();
        *total += u64::from(sample.sm_util);
        *count += 1;
    }
    totals
        .into_iter()
        .map(|(pid, (total, count))| ProcessLoad {
            pid,
            load: total as f64 / f64::from(count) / 100.0,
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
        may_manage, name_from_buffer, normalize_process_load, normalize_process_memory, Device,
        Functions, Probe, ProcessLoad, ProcessMemory, RawProcessInfo, RawProcessUtilization,
        INSUFFICIENT_SIZE, INTERVAL_US, LONGEST_INTERVAL_US, MAX_SAMPLES, NAME_BYTES, NOT_FOUND,
        SUCCESS, UNAVAILABLE_MEMORY,
    };
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::ffi::{c_char, CStr};
    use std::ptr;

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

    const NOW: u64 = 1_700_000_000_000_000;

    fn used(pid: u32, timestamp: u64, sm_util: u32) -> RawProcessUtilization {
        RawProcessUtilization {
            pid,
            timestamp,
            sm_util,
            ..RawProcessUtilization::default()
        }
    }

    thread_local! {
        /// What the stand-in driver holds, and which stamps it was asked from.
        static HELD: RefCell<Vec<RawProcessUtilization>> = const { RefCell::new(Vec::new()) };
        static ASKED: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
        static NAMES_READ: Cell<u32> = const { Cell::new(0) };
        /// How many times the sized call still has something to report.
        static ANSWERS: Cell<u32> = const { Cell::new(u32::MAX) };
        static TOO_MANY: Cell<bool> = const { Cell::new(false) };
    }

    /// Answers like the driver: the size first, then every sample after the
    /// stamp, and "not found" where there is none.
    unsafe extern "C" fn utilization(
        _: Device,
        samples: *mut RawProcessUtilization,
        count: *mut u32,
        since: u64,
    ) -> i32 {
        let held = HELD.with_borrow(|held| {
            held.iter()
                .copied()
                .filter(|sample| sample.timestamp > since)
                .collect::<Vec<_>>()
        });
        // SAFETY: The probe passes a live count, and room for that many.
        unsafe {
            if TOO_MANY.get() {
                *count = MAX_SAMPLES + 1;
                return INSUFFICIENT_SIZE;
            }
            if samples.is_null() {
                ASKED.with_borrow_mut(|asked| asked.push(since));
                // The room it asks for is for its whole buffer.
                *count = held.len() as u32 + 2;
                return INSUFFICIENT_SIZE;
            }
            if held.is_empty() || ANSWERS.get() == 0 {
                return NOT_FOUND;
            }
            for (index, sample) in held.iter().enumerate() {
                samples.add(index).write(*sample);
            }
        }
        SUCCESS
    }

    unsafe extern "C" fn processes(_: Device, count: *mut u32, out: *mut RawProcessInfo) -> i32 {
        if !out.is_null() {
            return NOT_FOUND;
        }
        // SAFETY: The probe passes a live count.
        unsafe { *count = 3 };
        INSUFFICIENT_SIZE
    }

    unsafe extern "C" fn device(slot: *const c_char, device: *mut Device) -> i32 {
        // SAFETY: The probe passes a terminated name and a live handle.
        unsafe {
            if CStr::from_ptr(slot) != c"0000:01:00.0" {
                return NOT_FOUND;
            }
            *device = ptr::dangling_mut::<u8>().cast();
        }
        SUCCESS
    }

    unsafe extern "C" fn named(_: Device, name: *mut c_char, _: u32) -> i32 {
        NAMES_READ.set(NAMES_READ.get() + 1);
        // SAFETY: The probe passes room for far more than these bytes.
        unsafe { name.copy_from_nonoverlapping(c"Example GPU".as_ptr(), 12) };
        SUCCESS
    }

    fn probe() -> Probe {
        Probe {
            functions: Functions {
                shutdown: None,
                device_by_pci: device,
                name: Some(named),
                utilization: None,
                memory: None,
                process_utilization: Some(utilization),
                graphics_processes: Some(processes),
                compute_processes: Some(processes),
            },
            known: HashMap::new(),
            _library: None,
        }
    }

    const SLOT: &str = "0000:01:00.0";

    fn loads(probe: &mut Probe, now: u64) -> Option<Vec<(u32, f64)>> {
        let loads = probe.read_at(SLOT, now)?.process_load?;
        Some(loads.iter().map(|each| (each.pid, each.load)).collect())
    }

    #[test]
    fn each_process_has_the_mean_of_its_valid_samples() {
        assert_eq!(
            normalize_process_load(&[
                used(40, 100, 80),
                used(50, 101, 101),
                used(0, 101, 50),
                used(60, 101, 0),
                used(40, 102, 25),
                used(40, 103, 0),
            ]),
            vec![
                ProcessLoad {
                    pid: 40,
                    load: 0.35,
                },
                ProcessLoad { pid: 60, load: 0.0 },
            ]
        );
    }

    #[test]
    fn a_first_reading_counts_only_the_last_second_and_each_later_one_what_is_new() {
        HELD.set(vec![
            used(40, NOW - 30_000_000, 100),
            used(40, NOW - 600_000, 20),
            used(40, NOW - 300_000, 40),
            // An entry the driver did not fill.
            used(40, u64::MAX, 90),
        ]);
        let mut probe = probe();
        let first = loads(&mut probe, NOW).unwrap();
        assert_eq!(first.len(), 1);
        assert!((first[0].1 - 0.3).abs() < 1e-9, "{first:?}");

        HELD.with_borrow_mut(|held| held.push(used(40, NOW + 500_000, 60)));
        assert_eq!(loads(&mut probe, NOW + INTERVAL_US), Some(vec![(40, 0.6)]));
        // Nothing new is nothing used, and the place is kept.
        assert_eq!(loads(&mut probe, NOW + 2 * INTERVAL_US), Some(Vec::new()));
        assert_eq!(
            ASKED.take(),
            [NOW - INTERVAL_US, NOW - 300_000, NOW + 500_000]
        );
        // After a long sleep, only what is recent counts.
        loads(&mut probe, NOW + 60 * INTERVAL_US);
        // A clock set back starts again from its own last second.
        loads(&mut probe, NOW - 60 * INTERVAL_US);
        assert_eq!(
            ASKED.take(),
            [
                NOW + 60 * INTERVAL_US - LONGEST_INTERVAL_US,
                NOW - 61 * INTERVAL_US
            ]
        );
    }

    #[test]
    fn a_reading_with_too_many_samples_does_not_stop_the_ones_after_it() {
        HELD.set(vec![used(40, NOW + 500_000, 60)]);
        TOO_MANY.set(true);
        let mut probe = probe();
        assert_eq!(loads(&mut probe, NOW), None);
        TOO_MANY.set(false);
        assert_eq!(loads(&mut probe, NOW + INTERVAL_US), Some(vec![(40, 0.6)]));
        assert_eq!(ASKED.take(), [NOW]);
    }

    #[test]
    fn processes_that_end_between_the_two_calls_are_none_and_not_an_unsupported_query() {
        HELD.set(vec![used(40, NOW - 1, 60)]);
        ANSWERS.set(0);
        let reading = probe().read_at(SLOT, NOW).expect("the adapter");
        assert_eq!(reading.process_load, Some(Vec::new()));
        assert_eq!(reading.process_memory, Some(Vec::new()));
    }

    #[test]
    fn an_adapters_name_is_read_once_while_it_is_there() {
        let mut probe = probe();
        for _ in 0..3 {
            let reading = probe.read_at(SLOT, NOW).expect("the adapter");
            assert_eq!(reading.name.as_deref(), Some("Example GPU"));
        }
        assert_eq!(NAMES_READ.get(), 1);
        assert_eq!(probe.read_at("0000:02:00.0", NOW), None);
    }

    #[test]
    fn only_an_adapter_known_to_be_anothers_is_not_asked_about() {
        assert!(may_manage("DRIVER=nvidia\nPCI_ID=10DE:2684\n"));
        assert!(may_manage("PCI_SLOT_NAME=0000:01:00.0\n"));
        assert!(may_manage(""));
        assert!(!may_manage("DRIVER=amdgpu\nPCI_ID=1002:73BF\n"));
        assert!(!may_manage("DRIVER=nouveau\nPCI_ID=10DE:2684\n"));
        assert!(!may_manage("PCI_ID=8086:9A49\n"));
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
