use libc::{RTLD_DEFAULT, RTLD_NOW, dlopen, dlsym};
use std::ffi::CString;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::SystemTime;

// ---- Native backends (DisplayServices / CoreDisplay) ----

type DSGetFn = unsafe extern "C" fn(u32, &mut f32) -> i32;
type DSSetFn = unsafe extern "C" fn(u32, f32) -> i32;
type CDGetFn = unsafe extern "C" fn(u32) -> f64;
type CDSetFn = unsafe extern "C" fn(u32, f64);

struct Backend {
    ds_get: Option<DSGetFn>,
    ds_set: Option<DSSetFn>,
    cd_get: Option<CDGetFn>,
    cd_set: Option<CDSetFn>,
}

static BACKEND: OnceLock<Backend> = OnceLock::new();

fn backend() -> &'static Backend {
    BACKEND.get_or_init(|| unsafe {
        let mut ds_get = None;
        let mut ds_set = None;
        let ds_lib = dlopen(
            CString::new(
                "/System/Library/PrivateFrameworks/DisplayServices.framework/DisplayServices",
            )
            .unwrap()
            .as_ptr(),
            RTLD_NOW,
        );
        if !ds_lib.is_null() {
            ds_get = Some(std::mem::transmute::<_, DSGetFn>(dlsym(
                ds_lib,
                CString::new("DisplayServicesGetBrightness")
                    .unwrap()
                    .as_ptr(),
            )));
            ds_set = Some(std::mem::transmute::<_, DSSetFn>(dlsym(
                ds_lib,
                CString::new("DisplayServicesSetBrightness")
                    .unwrap()
                    .as_ptr(),
            )));
        }

        let cd_get = {
            let ptr = dlsym(
                RTLD_DEFAULT,
                CString::new("CoreDisplay_Display_GetUserBrightness")
                    .unwrap()
                    .as_ptr(),
            );
            if ptr.is_null() {
                None
            } else {
                Some(std::mem::transmute::<_, CDGetFn>(ptr))
            }
        };
        let cd_set = {
            let ptr = dlsym(
                RTLD_DEFAULT,
                CString::new("CoreDisplay_Display_SetUserBrightness")
                    .unwrap()
                    .as_ptr(),
            );
            if ptr.is_null() {
                None
            } else {
                Some(std::mem::transmute::<_, CDSetFn>(ptr))
            }
        };

        Backend {
            ds_get,
            ds_set,
            cd_get,
            cd_set,
        }
    })
}

pub fn get_brightness(display_id: u32) -> Option<f64> {
    let b = backend();
    unsafe {
        // DisplayServices only works for built-in displays; fall through to DDC for externals
        if let Some(get) = b.ds_get {
            let mut val: f32 = 0.0;
            if get(display_id, &mut val) == 0 {
                return Some(val as f64);
            }
        }
    }
    // DisplayServices failed — external display. Try DDC, then CoreDisplay as fallback.
    if let Some(val) = ddc_get_brightness() {
        return Some(val);
    }
    unsafe {
        if let Some(get) = b.cd_get {
            return Some(get(display_id));
        }
    }
    None
}

pub fn set_brightness(display_id: u32, value: f64) -> bool {
    let b = backend();
    unsafe {
        // Probe with Get — DisplayServicesSetBrightness lies for external displays (returns 0 but no-op)
        if let Some(get) = b.ds_get {
            let mut probe: f32 = 0.0;
            if get(display_id, &mut probe) == 0 {
                // DisplayServices supports this display (built-in) — use Set
                if let Some(set) = b.ds_set {
                    if set(display_id, value as f32) == 0 {
                        return true;
                    }
                }
            }
        }
    }
    // External display — try DDC, then CoreDisplay as fallback.
    if ddc_set_brightness(value) {
        return true;
    }
    unsafe {
        if let Some(set) = b.cd_set {
            set(display_id, value);
            return true;
        }
    }
    false
}

// ---- DDC/CI backend for external displays (Apple Silicon) ----

type IoIteratorT = u32;
type CFStringRef = *const std::ffi::c_void;
type CFAllocatorRef = *const std::ffi::c_void;
type CFMutableDictionaryRef = *mut std::ffi::c_void;
type CFDictionaryRef = *const std::ffi::c_void;
type IOAVServiceRef = *mut std::ffi::c_void;

const KERN_SUCCESS: i32 = 0;
const MACH_PORT_NULL: u32 = 0;
const kCFStringEncodingUTF8: u32 = 0x08000100;

unsafe extern "C" {
    fn IOServiceMatching(name: *const i8) -> CFMutableDictionaryRef;
    fn IOServiceGetMatchingServices(
        port: u32,
        dict: CFDictionaryRef,
        iter: &mut IoIteratorT,
    ) -> i32;
    fn IOIteratorNext(iter: IoIteratorT) -> u32;
    fn IOObjectRelease(obj: u32) -> i32;
    fn IORegistryEntryCreateCFProperty(
        entry: u32,
        key: CFStringRef,
        alloc: CFAllocatorRef,
        opts: u32,
    ) -> *mut std::ffi::c_void;
    fn CFStringGetCStringPtr(str: CFStringRef, encoding: u32) -> *const i8;
    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        cstr: *const i8,
        encoding: u32,
    ) -> CFStringRef;
    fn CFRelease(cf: *const std::ffi::c_void);
}

struct DdcFns {
    create: unsafe extern "C" fn(CFAllocatorRef, u32) -> IOAVServiceRef,
    write: unsafe extern "C" fn(IOAVServiceRef, u32, u32, *mut u8, u32) -> i32,
    read: unsafe extern "C" fn(IOAVServiceRef, u32, u32, *mut u8, u32) -> i32,
}

fn ddc_fns() -> Option<&'static DdcFns> {
    static FNS: OnceLock<Option<DdcFns>> = OnceLock::new();
    FNS.get_or_init(|| unsafe {
        let lib = dlopen(
            CString::new("/System/Library/Frameworks/IOKit.framework/IOKit")
                .unwrap()
                .as_ptr(),
            RTLD_NOW,
        );
        if lib.is_null() {
            return None;
        }
        let create = load_fn(lib, "IOAVServiceCreateWithService")?;
        let write = load_fn(lib, "IOAVServiceWriteI2C")?;
        let read = load_fn(lib, "IOAVServiceReadI2C")?;
        Some(DdcFns {
            create,
            write,
            read,
        })
    })
    .as_ref()
}

unsafe fn load_fn<T>(lib: *mut std::ffi::c_void, name: &str) -> Option<T> {
    let cname = CString::new(name).unwrap();
    let ptr: *mut std::ffi::c_void = unsafe { dlsym(lib, cname.as_ptr()) };
    if ptr.is_null() {
        None
    } else {
        assert_eq!(size_of::<*mut std::ffi::c_void>(), size_of::<T>());
        Some(unsafe { std::mem::transmute_copy::<*mut std::ffi::c_void, T>(&ptr) })
    }
}

struct DdcSession {
    service: IOAVServiceRef,
    max_brightness: u16,
}

unsafe impl Send for DdcSession {}

static DDC_SESSIONS: LazyLock<Mutex<Option<Vec<DdcSession>>>> = LazyLock::new(|| Mutex::new(None));

// Throttle DDC reads: avoid I²C wakeups during high-frequency poll timer
const DDC_READ_COOLDOWN_MS: u64 = 5000;
static LAST_DDC_READ: AtomicU64 = AtomicU64::new(0);
static CACHED_DDC_BRIGHTNESS: Mutex<Option<f64>> = Mutex::new(None);

pub fn expire_ddc_cache() {
    LAST_DDC_READ.store(0, Ordering::Relaxed);
}

fn ensure_ddc_init() {
    let mut guard = DDC_SESSIONS.lock().unwrap();
    if guard.is_some() {
        return;
    }
    *guard = Some(discover_ddc_sessions());
}

pub fn reset_ddc() {
    let mut guard = DDC_SESSIONS.lock().unwrap();
    *guard = None;
}

fn discover_ddc_sessions() -> Vec<DdcSession> {
    let fns = match ddc_fns() {
        Some(f) => f,
        None => return vec![],
    };

    unsafe {
        let mut iter: IoIteratorT = 0;
        let name = CString::new("DCPAVServiceProxy").unwrap();
        let matching = IOServiceMatching(name.as_ptr());
        if IOServiceGetMatchingServices(MACH_PORT_NULL, matching, &mut iter) != KERN_SUCCESS {
            return vec![];
        }

        let mut sessions = vec![];

        loop {
            let entry = IOIteratorNext(iter);
            if entry == 0 {
                break;
            }

            let loc_key = CFStringCreateWithCString(
                std::ptr::null(),
                c"Location".as_ptr(),
                kCFStringEncodingUTF8,
            );
            let loc_ref = IORegistryEntryCreateCFProperty(entry, loc_key, std::ptr::null(), 0);
            CFRelease(loc_key as *const std::ffi::c_void);

            let mut is_external = true;
            if !loc_ref.is_null() {
                let cstr = CFStringGetCStringPtr(loc_ref as CFStringRef, kCFStringEncodingUTF8);
                if !cstr.is_null() {
                    let s = std::ffi::CStr::from_ptr(cstr).to_string_lossy();
                    is_external = s == "External";
                }
                CFRelease(loc_ref);
            }

            if !is_external {
                IOObjectRelease(entry);
                continue;
            }

            let service = (fns.create)(std::ptr::null(), entry);
            IOObjectRelease(entry);

            if service.is_null() {
                continue;
            }

            // Try DDC read to validate and get max
            let mut cmd = build_ddc_read_cmd(0x10);
            if (fns.write)(service, 0x37, 0x51, cmd.as_mut_ptr(), cmd.len() as u32) == KERN_SUCCESS
            {
                std::thread::sleep(std::time::Duration::from_millis(50));
                let mut resp = [0u8; 12];
                if (fns.read)(service, 0x37, 0x00, resp.as_mut_ptr(), resp.len() as u32)
                    == KERN_SUCCESS
                    && resp[2] == 0x02
                {
                    let max_brightness = ((resp[6] as u16) << 8) | (resp[7] as u16);
                    sessions.push(DdcSession {
                        service,
                        max_brightness,
                    });
                }
            }
        }

        IOObjectRelease(iter);
        sessions
    }
}

fn build_ddc_read_cmd(vcp: u8) -> [u8; 4] {
    let mut cmd = [0x82, 0x01, vcp, 0];
    cmd[3] = 0x6e ^ cmd[0] ^ cmd[1] ^ cmd[2];
    cmd
}

fn build_ddc_write_cmd(vcp: u8, value: u16) -> [u8; 6] {
    let hi = (value >> 8) as u8;
    let lo = (value & 0xff) as u8;
    let mut cmd = [0x84, 0x03, vcp, hi, lo, 0];
    cmd[5] = 0x6e ^ 0x51 ^ cmd[0] ^ cmd[1] ^ cmd[2] ^ cmd[3] ^ cmd[4];
    cmd
}

fn ddc_get_brightness() -> Option<f64> {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    if now - LAST_DDC_READ.load(Ordering::Relaxed) < DDC_READ_COOLDOWN_MS {
        return *CACHED_DDC_BRIGHTNESS.lock().unwrap();
    }

    ensure_ddc_init();
    let guard = DDC_SESSIONS.lock().unwrap();
    let session = guard.as_ref()?.first()?;
    let fns = ddc_fns()?;

    unsafe {
        let mut cmd = build_ddc_read_cmd(0x10);
        if (fns.write)(
            session.service,
            0x37,
            0x51,
            cmd.as_mut_ptr(),
            cmd.len() as u32,
        ) != KERN_SUCCESS
        {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut resp = [0u8; 12];
        if (fns.read)(
            session.service,
            0x37,
            0x00,
            resp.as_mut_ptr(),
            resp.len() as u32,
        ) != KERN_SUCCESS
        {
            return None;
        }
        if resp[2] != 0x02 {
            return None;
        }
        let cur = ((resp[8] as u16) << 8) | (resp[9] as u16);
        if session.max_brightness == 0 {
            return None;
        }
        let val = Some(cur as f64 / session.max_brightness as f64);
        let ts = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        LAST_DDC_READ.store(ts, Ordering::Relaxed);
        *CACHED_DDC_BRIGHTNESS.lock().unwrap() = val;
        val
    }
}

fn ddc_set_brightness(value: f64) -> bool {
    ensure_ddc_init();
    let guard = DDC_SESSIONS.lock().unwrap();
    let session = match guard.as_ref().and_then(|s| s.first()) {
        Some(s) => s,
        None => return false,
    };
    let fns = match ddc_fns() {
        Some(f) => f,
        None => return false,
    };

    let ddc_val = (value * session.max_brightness as f64).round() as u16;
    let ddc_val = ddc_val.min(session.max_brightness).max(0);

    unsafe {
        let mut cmd = build_ddc_write_cmd(0x10, ddc_val);
        for _ in 0..3 {
            if (fns.write)(
                session.service,
                0x37,
                0x51,
                cmd.as_mut_ptr(),
                cmd.len() as u32,
            ) == KERN_SUCCESS
            {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    }
    false
}
