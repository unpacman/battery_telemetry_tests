//! v2.6 native laptop telemetry — works without Open Hardware Monitor, installs nothing.
//!
//! * Discrete NVIDIA GPU: NVML (`nvml.dll`, shipped with every NVIDIA driver in System32), loaded at run time.
//!   Power (mW), utilisation and temperature, exactly what the driver reports.
//! * CPU package / cores / integrated graphics / DRAM: the Windows "Energy Meter" performance counters (RAPL exposed by
//!   the platform's Energy Metering Interface).  Present on many Intel laptops with recent Windows builds; absent on
//!   others — `probe()` says which.  No kernel driver is loaded by this app.
//!
//! Everything is optional: missing libraries or counters simply yield None.  Native values are preferred; Open Hardware
//! Monitor fills the gaps (hw::merge_latest / merge_minute).  On Optimus laptops, querying a sleeping NVIDIA GPU can wake
//! it, so with `[TELEMETRY] native_gpu = auto` NVML is polled only on AC power or while Open Hardware Monitor runs.

#[derive(Clone, Copy, Debug, Default)]
pub struct GpuNow { pub power_w: Option<f32>, pub load: Option<f32>, pub temp: Option<f32> }

#[derive(Clone, Copy, Debug, Default)]
pub struct CpuNow { pub pkg_w: Option<f32>, pub cores_w: Option<f32>, pub gfx_w: Option<f32>, pub dram_w: Option<f32> }

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    type Init = unsafe extern "C" fn() -> i32;
    type Handle = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
    type Power = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
    #[repr(C)] struct Util { gpu: u32, mem: u32 }
    type UtilF = unsafe extern "C" fn(*mut c_void, *mut Util) -> i32;
    type Temp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;

    pub struct Nvml { dev: *mut c_void, power: Power, util: Option<UtilF>, temp: Option<Temp> }
    unsafe impl Send for Nvml {}

    fn w(s: &str) -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() }

    impl Nvml {
        pub fn open() -> Option<Nvml> {
            unsafe {
                let mut lib = LoadLibraryW(w("nvml.dll").as_ptr());
                if lib.is_null() {
                    let p = format!(r"{}\NVIDIA Corporation\NVSMI\nvml.dll", std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into()));
                    lib = LoadLibraryW(w(&p).as_ptr());
                }
                if lib.is_null() { return None; }
                let f = |n: &str| GetProcAddress(lib, format!("{n}\0").as_ptr());
                let init: Init = std::mem::transmute(f("nvmlInit_v2")?);
                let handle: Handle = std::mem::transmute(f("nvmlDeviceGetHandleByIndex_v2")?);
                let power: Power = std::mem::transmute(f("nvmlDeviceGetPowerUsage")?);
                let util: Option<UtilF> = f("nvmlDeviceGetUtilizationRates").map(|p| std::mem::transmute(p));
                let temp: Option<Temp> = f("nvmlDeviceGetTemperature").map(|p| std::mem::transmute(p));
                if init() != 0 { return None; }
                let mut dev = std::ptr::null_mut();
                if handle(0, &mut dev) != 0 || dev.is_null() { return None; }
                Some(Nvml { dev, power, util, temp })
            }
        }
        pub fn read(&self) -> GpuNow {
            unsafe {
                let mut mw = 0u32;
                let power_w = ((self.power)(self.dev, &mut mw) == 0).then(|| mw as f32 / 1000.0);
                let load = self.util.and_then(|f| { let mut u = Util { gpu: 0, mem: 0 }; (f(self.dev, &mut u) == 0).then(|| u.gpu as f32) });
                let temp = self.temp.and_then(|f| { let mut t = 0u32; (f(self.dev, 0, &mut t) == 0).then(|| t as f32) });
                GpuNow { power_w, load, temp }
            }
        }
    }

    use windows_sys::Win32::System::Performance::*;
    pub struct Emi { q: isize, c: isize }
    unsafe impl Send for Emi {}
    impl Emi {
        pub fn open() -> Option<Emi> {
            unsafe {
                let mut q = 0isize;
                if PdhOpenQueryW(std::ptr::null(), 0, &mut q) != 0 { return None; }
                let mut c = 0isize;
                if PdhAddEnglishCounterW(q, w(r"\Energy Meter(*)\Power").as_ptr(), 0, &mut c) != 0 { PdhCloseQuery(q); return None; }
                if PdhCollectQueryData(q) != 0 { PdhCloseQuery(q); return None; }
                let e = Emi { q, c };
                // must expose at least one RAPL instance
                if e.values().is_empty() { PdhCloseQuery(q); return None; }
                Some(e)
            }
        }
        fn values(&self) -> Vec<(String, f64)> {
            unsafe {
                let _ = PdhCollectQueryData(self.q);
                let (mut size, mut n) = (0u32, 0u32);
                let _ = PdhGetFormattedCounterArrayW(self.c, PDH_FMT_DOUBLE, &mut size, &mut n, std::ptr::null_mut());
                if size == 0 { return vec![]; }
                let mut buf = vec![0u8; size as usize];
                if PdhGetFormattedCounterArrayW(self.c, PDH_FMT_DOUBLE, &mut size, &mut n, buf.as_mut_ptr() as *mut _) != 0 { return vec![]; }
                let items = std::slice::from_raw_parts(buf.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W, n as usize);
                items.iter().filter(|i| i.FmtValue.CStatus == 0).map(|i| {
                    let mut l = 0; while *i.szName.add(l) != 0 { l += 1; }
                    (String::from_utf16_lossy(std::slice::from_raw_parts(i.szName, l)), i.FmtValue.Anonymous.doubleValue)
                }).collect()
            }
        }
        /// The counter reports milliwatts.
        pub fn read(&self) -> CpuNow {
            let mut o = CpuNow::default();
            for (name, v) in self.values() {
                let n = name.to_ascii_uppercase();
                let x = Some((v / 1000.0) as f32).filter(|x| x.is_finite() && *x >= 0.0 && *x < 400.0);
                if n.ends_with("_PKG") { o.pkg_w = x } else if n.ends_with("_PP0") { o.cores_w = x } else if n.ends_with("_PP1") { o.gfx_w = x } else if n.ends_with("_DRAM") { o.dram_w = x }
            }
            o
        }
        pub fn names(&self) -> Vec<String> { self.values().into_iter().map(|v| v.0).collect() }
    }
    impl Drop for Emi { fn drop(&mut self) { unsafe { PdhCloseQuery(self.q); } } }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub struct Nvml;
    impl Nvml { pub fn open() -> Option<Nvml> { None } pub fn read(&self) -> GpuNow { GpuNow::default() } }
    pub struct Emi;
    impl Emi { pub fn open() -> Option<Emi> { None } pub fn read(&self) -> CpuNow { CpuNow::default() } pub fn names(&self) -> Vec<String> { vec![] } }
}

pub use imp::{Emi, Nvml};

/// What is available on this machine (CLI `telemetry probe`, dashboard Data page).
pub fn probe() -> serde_json::Value {
    let gpu = Nvml::open().map(|n| n.read());
    let emi = Emi::open();
    serde_json::json!({
        "nvml": gpu.map(|g| serde_json::json!({"power_w": g.power_w, "load": g.load, "temp": g.temp})),
        "energy_meter": emi.as_ref().map(|e| serde_json::json!({"instances": e.names(), "now": {"pkg_w": e.read().pkg_w, "cores_w": e.read().cores_w, "gfx_w": e.read().gfx_w, "dram_w": e.read().dram_w}})),
    })
}
