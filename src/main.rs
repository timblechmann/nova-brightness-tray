#![allow(non_snake_case, non_upper_case_globals)]

use std::ffi::CString;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::time::SystemTime;

use objc2::encode::{Encode, Encoding};

unsafe extern "C" {
    fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
}
const QOS_CLASS_BACKGROUND: u32 = 0x09;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, NSObject, Sel};
use objc2::{ClassType, class, msg_send, sel};

mod brightness;

// ---- CG geometry types (implementing Encode for FFI) ----

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}
impl CGPoint {
    const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}
unsafe impl Encode for CGPoint {
    const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGSize {
    width: f64,
    height: f64,
}
impl CGSize {
    const fn new(width: f64, height: f64) -> Self {
        Self { width, height }
    }
}
unsafe impl Encode for CGSize {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}
impl CGRect {
    const fn new(origin: CGPoint, size: CGSize) -> Self {
        Self { origin, size }
    }
}
unsafe impl Encode for CGRect {
    const ENCODING: Encoding = Encoding::Struct("CGRect", &[CGPoint::ENCODING, CGSize::ENCODING]);
}

type NSPoint = CGPoint;
type NSSize = CGSize;
type NSRect = CGRect;

// ---- State ----

#[derive(Clone, Debug)]
struct DisplayInfo {
    id: u32,
    name: String,
    brightness: f64,
}

static DISPLAYS: Mutex<Vec<DisplayInfo>> = Mutex::new(Vec::new());
static STATUS_ITEM: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
static BRIDGE_INSTANCE: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
struct SliderPtr(*mut AnyObject);
// SAFETY: SliderPtr only used on main thread inside Mutex.
// NSSlider lifetime == NSMenu lifetime — rebuilt on display change.
unsafe impl Send for SliderPtr {}
unsafe impl Sync for SliderPtr {}

static SLIDER_REFS: Mutex<Vec<SliderPtr>> = Mutex::new(Vec::new());
static POLL_TIMER: AtomicPtr<AnyObject> = AtomicPtr::new(std::ptr::null_mut());
static DISPLAYS_DIRTY: AtomicBool = AtomicBool::new(false);

// Throttle: max 10 writes/sec per display (100ms cooldown)
const COOLDOWN_MS: u64 = 100;
static WRITE_COOLDOWN: [AtomicU64; 8] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

fn write_throttled(tag: usize) -> bool {
    if tag >= WRITE_COOLDOWN.len() {
        return false;
    }
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let last = WRITE_COOLDOWN[tag].load(Ordering::Relaxed);
    if now - last < COOLDOWN_MS {
        return true;
    }
    WRITE_COOLDOWN[tag].store(now, Ordering::Relaxed);
    false
}

// ---- NSString helpers ----

fn ns_string(s: &str) -> *mut AnyObject {
    unsafe {
        let cs = CString::new(s).unwrap();
        msg_send![class!(NSString), stringWithUTF8String: cs.as_ptr()]
    }
}

fn string_from_ns(s: *mut AnyObject) -> String {
    unsafe {
        if s.is_null() {
            return String::new();
        }
        let cstr: *const i8 = msg_send![s, UTF8String];
        if cstr.is_null() {
            return String::new();
        }
        std::ffi::CStr::from_ptr(cstr)
            .to_string_lossy()
            .into_owned()
    }
}

// ---- Enumerate displays via NSScreen ----

fn enumerate_displays() -> Vec<DisplayInfo> {
    unsafe {
        let screens: *mut AnyObject = msg_send![class!(NSScreen), screens];
        let count: usize = msg_send![screens, count];
        let mut result = Vec::new();

        for i in 0..count {
            let screen: *mut AnyObject = msg_send![screens, objectAtIndex: i as u64];
            let desc: *mut AnyObject = msg_send![screen, deviceDescription];
            let num: *mut AnyObject = msg_send![desc, objectForKey: ns_string("NSScreenNumber")];
            if num.is_null() {
                continue;
            }
            let display_id: u32 = msg_send![num, unsignedIntValue];

            let name: *mut AnyObject = msg_send![screen, localizedName];
            let name_str = string_from_ns(name);

            let brightness = brightness::get_brightness(display_id).unwrap_or(0.5);

            result.push(DisplayInfo {
                id: display_id,
                name: name_str,
                brightness,
            });
        }

        result
    }
}

// ---- Tray icon ----
// Sun parameters (fraction of icon size) match build.rs exactly.

fn create_tray_icon() -> *mut AnyObject {
    const S: f64 = 18.0;
    const CENTER: f64 = S / 2.0;
    const BODY_R: f64 = 0.278 * S;
    const RAY_INNER_LONG: f64 = 0.25 * S;
    const RAY_OUTER_LONG: f64 = 0.417 * S;
    const RAY_INNER_SHORT: f64 = 0.222 * S;
    const RAY_OUTER_SHORT: f64 = 0.361 * S;
    const RAY_W: f64 = (0.055 * S).max(1.0);

    unsafe {
        let image: *mut AnyObject = msg_send![class!(NSImage), alloc];
        let image: *mut AnyObject = msg_send![image, initWithSize: NSSize::new(S, S)];
        let _: () = msg_send![image, lockFocus];

        let color: *mut AnyObject = msg_send![class!(NSColor), blackColor];
        let _: () = msg_send![color, set];

        // Sun rays — 12 rays, alternating length
        for (i, angle_deg) in [0, 30, 60, 90, 120, 150, 180, 210, 240, 270, 300, 330]
            .iter()
            .enumerate()
        {
            let rad = *angle_deg as f64 * std::f64::consts::PI / 180.0;
            let (inner_r, outer_r) = if i % 2 == 0 {
                (RAY_INNER_LONG, RAY_OUTER_LONG)
            } else {
                (RAY_INNER_SHORT, RAY_OUTER_SHORT)
            };
            let (x1, y1) = (CENTER + rad.cos() * inner_r, CENTER + rad.sin() * inner_r);
            let (x2, y2) = (CENTER + rad.cos() * outer_r, CENTER + rad.sin() * outer_r);
            let line: *mut AnyObject = msg_send![class!(NSBezierPath), bezierPath];
            let _: () = msg_send![line, moveToPoint: NSPoint::new(x1, y1)];
            let _: () = msg_send![line, lineToPoint: NSPoint::new(x2, y2)];
            let _: () = msg_send![line, setLineWidth: RAY_W];
            let _: () = msg_send![line, stroke];
        }

        // Sun body — filled circle
        let body: *mut AnyObject = msg_send![
            class!(NSBezierPath),
            bezierPathWithOvalInRect: NSRect::new(
                NSPoint::new(CENTER - BODY_R, CENTER - BODY_R),
                NSSize::new(BODY_R * 2.0, BODY_R * 2.0),
            )
        ];
        let _: () = msg_send![body, fill];

        let _: () = msg_send![image, unlockFocus];
        let _: () = msg_send![image, setTemplate: Bool::YES];
        image
    }
}

// ---- Menu building ----

fn build_menu(bridge: *mut AnyObject) -> *mut AnyObject {
    unsafe {
        let menu: *mut AnyObject = msg_send![class!(NSMenu), alloc];
        let menu: *mut AnyObject = msg_send![menu, initWithTitle: ns_string("")];
        let _: () = msg_send![menu, setAutoenablesItems: Bool::NO];
        let _: () = msg_send![menu, setDelegate: bridge];

        // Header
        let header_item: *mut AnyObject = msg_send![class!(NSMenuItem), alloc];
        let header_item: *mut AnyObject = msg_send![
            header_item,
            initWithTitle: ns_string("Nova display brightness"),
            action: None::<Sel>,
            keyEquivalent: ns_string("")
        ];
        let _: () = msg_send![header_item, setEnabled: Bool::NO];
        let _: () = msg_send![menu, addItem: header_item];

        // Separator after header
        let sep1: *mut AnyObject = msg_send![class!(NSMenuItem), separatorItem];
        let _: () = msg_send![menu, addItem: sep1];

        let displays = DISPLAYS.lock().unwrap();
        let mut slider_refs = SLIDER_REFS.lock().unwrap();
        slider_refs.clear();

        for (i, display) in displays.iter().enumerate() {
            let title_label = if display.name.is_empty() {
                ns_string(&format!("Display {}", i + 1))
            } else {
                ns_string(&display.name)
            };
            let label_item: *mut AnyObject = msg_send![class!(NSMenuItem), alloc];
            let label_item: *mut AnyObject = msg_send![
                label_item,
                initWithTitle: title_label,
                action: None::<Sel>,
                keyEquivalent: ns_string("")
            ];
            let _: () = msg_send![label_item, setEnabled: Bool::NO];
            let _: () = msg_send![menu, addItem: label_item];

            // Container view for slider
            let container: *mut AnyObject = msg_send![class!(NSView), alloc];
            let container: *mut AnyObject = msg_send![container, initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(200.0, 30.0))];

            // Slider
            let slider: *mut AnyObject = msg_send![class!(NSSlider), alloc];
            let slider: *mut AnyObject = msg_send![slider, initWithFrame: NSRect::new(NSPoint::new(10.0, 4.0), NSSize::new(180.0, 22.0))];
            let _: () = msg_send![slider, setMinValue: 0.0];
            let _: () = msg_send![slider, setMaxValue: 1.0];
            let _: () = msg_send![slider, setDoubleValue: display.brightness];
            let _: () = msg_send![slider, setTarget: bridge];
            let _: () = msg_send![slider, setAction: sel!(sliderChanged:)];
            let _: () = msg_send![slider, setTag: i as isize];
            let _: () = msg_send![slider, setContinuous: Bool::YES];
            let _: () = msg_send![container, addSubview: slider];

            slider_refs.push(SliderPtr(slider));

            // Menu item for slider
            let slider_item: *mut AnyObject = msg_send![class!(NSMenuItem), alloc];
            let slider_item: *mut AnyObject = msg_send![
                slider_item,
                initWithTitle: ns_string(""),
                action: None::<Sel>,
                keyEquivalent: ns_string("")
            ];
            let _: () = msg_send![slider_item, setView: container];
            let _: () = msg_send![menu, addItem: slider_item];
        }

        drop(displays);
        drop(slider_refs);

        // Separator before quit
        let sep2: *mut AnyObject = msg_send![class!(NSMenuItem), separatorItem];
        let _: () = msg_send![menu, addItem: sep2];

        // Quit
        let quit_item: *mut AnyObject = msg_send![class!(NSMenuItem), alloc];
        let quit_item: *mut AnyObject = msg_send![
            quit_item,
            initWithTitle: ns_string("Quit"),
            action: sel!(quitClicked:),
            keyEquivalent: ns_string("q")
        ];
        let _: () = msg_send![quit_item, setTarget: bridge];
        let _: () = msg_send![menu, addItem: quit_item];

        menu
    }
}

// ---- Update sliders (no menu rebuild) ----

fn poll_displays() {
    let mut displays = DISPLAYS.lock().unwrap();
    for display in displays.iter_mut() {
        if let Some(b) = brightness::get_brightness(display.id) {
            display.brightness = b;
        }
    }
}

fn refresh_sliders() {
    let displays = DISPLAYS.lock().unwrap();
    let sliders = SLIDER_REFS.lock().unwrap();
    for (i, slider) in sliders.iter().enumerate() {
        if let Some(display) = displays.get(i) {
            unsafe {
                let _: () = msg_send![slider.0, setDoubleValue: display.brightness];
            }
        }
    }
}

// ---- Timer management ----

fn start_poll_timer() {
    let timer = POLL_TIMER.load(Ordering::Relaxed);
    if !timer.is_null() {
        return;
    }
    let bridge = BRIDGE_INSTANCE.load(Ordering::Relaxed);
    if bridge.is_null() {
        return;
    }
    unsafe {
        let t: *mut AnyObject = msg_send![
            class!(NSTimer),
            scheduledTimerWithTimeInterval: 1.0,
            target: bridge,
            selector: sel!(updateSliders:),
            userInfo: std::ptr::null_mut::<AnyObject>(),
            repeats: Bool::YES
        ];
        let _: () = msg_send![t, setTolerance: 0.5];
        let _: *mut AnyObject = msg_send![t, retain];
        POLL_TIMER.store(t, Ordering::Relaxed);
    }
}

fn stop_poll_timer() {
    let timer = POLL_TIMER.swap(std::ptr::null_mut(), Ordering::Relaxed);
    if !timer.is_null() {
        unsafe {
            let _: () = msg_send![timer, invalidate];
            let _: () = msg_send![timer, release];
        }
    }
}

// ---- Bridge class callbacks ----

extern "C-unwind" fn slider_callback(_this: &NSObject, _cmd: Sel, sender: &NSObject) {
    let tag: isize = unsafe { msg_send![sender, tag] };
    let value: f64 = unsafe { msg_send![sender, doubleValue] };

    let mut displays = DISPLAYS.lock().unwrap();
    if let Some(display) = displays.get_mut(tag as usize) {
        display.brightness = value;
        // Throttle hardware writes to 10/sec to reduce I2C wakeups
        if !write_throttled(tag as usize) {
            brightness::set_brightness(display.id, value);
        }
    }
}

extern "C-unwind" fn screen_params_changed_callback(
    _this: &NSObject,
    _cmd: Sel,
    _notif: &NSObject,
) {
    DISPLAYS_DIRTY.store(true, Ordering::Relaxed);
}

extern "C-unwind" fn update_sliders_callback(_this: &NSObject, _cmd: Sel, _sender: &NSObject) {
    poll_displays();
    refresh_sliders();
}

extern "C-unwind" fn menu_will_open_callback(_this: &NSObject, _cmd: Sel, _menu: &NSObject) {
    // If displays changed (plug/unplug), rebuild entire menu with new slider refs
    if DISPLAYS_DIRTY.swap(false, Ordering::Relaxed) {
        brightness::reset_ddc(); // force DDC session re-discovery (stale IOAVService)
        let new_displays = enumerate_displays();
        {
            let mut displays = DISPLAYS.lock().unwrap();
            *displays = new_displays;
        }
        let bridge = BRIDGE_INSTANCE.load(Ordering::Relaxed);
        let menu = build_menu(bridge);
        let si = STATUS_ITEM.load(Ordering::Relaxed);
        if !si.is_null() {
            unsafe {
                let _: () = msg_send![si, setMenu: menu];
            }
        }
    }
    // Poll brightness and update sliders to current values
    poll_displays();
    refresh_sliders();
    start_poll_timer();
}

extern "C-unwind" fn menu_did_close_callback(_this: &NSObject, _cmd: Sel, _menu: &NSObject) {
    stop_poll_timer();
    brightness::expire_ddc_cache(); // force fresh DDC read on next menu open
}

extern "C-unwind" fn quit_callback(_this: &NSObject, _cmd: Sel, _sender: &NSObject) {
    stop_poll_timer();
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![app, terminate: std::ptr::null_mut::<AnyObject>()];
    }
}

fn register_bridge_class() -> &'static AnyClass {
    let name = CString::new("BrightnessBridge").unwrap();
    let mut builder = ClassBuilder::new(&name, NSObject::class())
        .expect("Failed to create BrightnessBridge class");
    unsafe {
        builder.add_method(
            sel!(sliderChanged:),
            slider_callback as extern "C-unwind" fn(_, _, _),
        );
        builder.add_method(
            sel!(updateSliders:),
            update_sliders_callback as extern "C-unwind" fn(_, _, _),
        );
        builder.add_method(
            sel!(menuWillOpen:),
            menu_will_open_callback as extern "C-unwind" fn(_, _, _),
        );
        builder.add_method(
            sel!(menuDidClose:),
            menu_did_close_callback as extern "C-unwind" fn(_, _, _),
        );
        builder.add_method(
            sel!(screenParamsChanged:),
            screen_params_changed_callback as extern "C-unwind" fn(_, _, _),
        );
        builder.add_method(
            sel!(quitClicked:),
            quit_callback as extern "C-unwind" fn(_, _, _),
        );
    }
    builder.register()
}

// ---- Main ----

fn main() {
    unsafe {
        // Create NSApplication first (loads AppKit framework into runtime)
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let _: bool = msg_send![app, setActivationPolicy: 1i64]; // NSApplicationActivationPolicyAccessory = 1

        // Set main thread QoS to Background — eco-friendly, no rush
        pthread_set_qos_class_self_np(QOS_CLASS_BACKGROUND, 0);

        // Init brightness backend
        brightness::get_brightness(0);

        // Enumerate displays and store
        let displays = enumerate_displays();
        *DISPLAYS.lock().unwrap() = displays;

        // Register bridge class and create instance
        let bridge_class = register_bridge_class();
        let bridge: *mut AnyObject = msg_send![bridge_class, new];
        let _: *mut AnyObject = msg_send![bridge, retain];
        BRIDGE_INSTANCE.store(bridge, Ordering::Relaxed);

        // Create status item
        let status_bar: *mut AnyObject = msg_send![class!(NSStatusBar), systemStatusBar];
        let status_item: *mut AnyObject = msg_send![status_bar, statusItemWithLength: -1.0]; // NSVariableStatusItemLength
        let _: *mut AnyObject = msg_send![status_item, retain];
        STATUS_ITEM.store(status_item, Ordering::Relaxed);

        // Set icon
        let icon = create_tray_icon();
        let button: *mut AnyObject = msg_send![status_item, button];
        let _: () = msg_send![button, setImage: icon];

        // Watch for display connect/disconnect
        let nc: *mut AnyObject = msg_send![class!(NSNotificationCenter), defaultCenter];
        let _: () = msg_send![nc, addObserver: bridge, selector: sel!(screenParamsChanged:), name: ns_string("NSApplicationDidChangeScreenParametersNotification"), object: std::ptr::null_mut::<AnyObject>()];

        // Build initial menu (no background timer — poll only while menu is open)
        let menu = build_menu(bridge);
        let _: () = msg_send![status_item, setMenu: menu];

        // Run event loop
        let _: () = msg_send![app, run];
    }
}
