// Headset call button (owner 2026-11-20: "the poly voyager legend 50 has a
// button on it, can that button be used to answer calls?").
//
// Front-desk staff wear Poly Bluetooth headsets. This module lets the
// headset's call button answer and hang up VISTA calls the way Teams and Zoom
// do it. Two routes, both read here in the shell (the Phone tab page cannot
// reach either from inside WebView2):
//
//   * USB headset adapters (Poly BT700 and the like) appear to Windows as a
//     HID "Telephony / Headset" collection. The call button reports Hook
//     Switch (usage page 0x0B, usage 0x20); the host drives the Ring
//     (LED page 0x08, usage 0x18) and Off-Hook (0x17) lights (USB-IF HID
//     Usage Tables 1.5, sections 11 and 14). Read with Windows' own HID API
//     (hid.dll), opened SHARED so Teams or Zoom keep working beside us.
//   * EXPERIMENT (owner "Both", 2026-11-20): a headset paired to Windows' own
//     Bluetooth (the desks' ASUS USB-BT600) has no HID collection; Windows'
//     CallControl API is the only door. Microsoft documents it only with a
//     Windows 8 sample, so it is logged and judged on the owner's test build.
//
// The shell never touches a call. A press goes to the Phone tab
// (window.__VISTA_HEADSET_BUTTON) and the page decides (owner 2026-11-20):
// answer while it rings here, hang up a plain two-person call, pass a
// 2-second press on like Ignore, and do nothing during a transfer or hold.
// The lights follow VISTA's own call state (the RINGING / CALL_ACTIVE signals
// the page already sends). Everything is logged to headset.log in the app's
// local data folder, never a caller's number or name, so a desk's headset can
// be diagnosed from the file alone.
//
// 0.3.7 (owner's Yealink MP45 test, 2026-12-03):
//   * Mute. The MP45's mute button only lit its LED; the caller still heard
//     the receptionist. Like Teams phones, it expects the HOST to mute. Its
//     mute control now asks the Phone page to mute Amazon
//     (window.__VISTA_HEADSET_MUTE, see logic::mute_script), and the page
//     reports Amazon's mute back (window.__VISTA_CALL_MUTED, the
//     __call_muted__ sentinel in lib.rs) so the Mute light follows Amazon,
//     including mute and unmute clicked on screen (set_call_muted).
//   * Hang-up. A cradle handset put back down on a call always hangs up, even
//     right after answering (owner: "Always hang up"): Press::Hangup, kind
//     'hangup' for the page, past the press gate. Only a desk phone's Hook
//     Switch is a cradle (absolute, on a device with a dial pad, or the MP45
//     by USB id: logic::classify_hook). A headset's absolute (toggle) Hook
//     Switch keeps the 0.3.6 rules, double-tap guards included.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use tauri::AppHandle;

// The pure rules (presses, lights, the hook tracker, Line Busy Tone pairing):
// headset/logic.rs, tested in CI through tests/headset_logic.rs.
mod logic;
pub use logic::*;

// ─── Log (headset.log; no caller details, ever) ─────────────────────

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
static LOG_LOCK: Mutex<()> = Mutex::new(());
const LOG_MAX_BYTES: u64 = 256 * 1024;

/// One line in headset.log (and on stderr in a dev build).
pub fn log(msg: impl AsRef<str>) {
    let msg = msg.as_ref();
    #[cfg(debug_assertions)]
    eprintln!("[headset] {msg}");
    let Some(path) = LOG_PATH.get() else {
        return;
    };
    let _guard = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if fs::metadata(path).is_ok_and(|m| m.len() > LOG_MAX_BYTES) {
        let _ = fs::rename(path, path.with_extension("log.1"));
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let _ = writeln!(f, "{ms} {msg}");
    }
}

// ─── Wiring ─────────────────────────────────────────────────────────

static GATE: Mutex<PressGate> = Mutex::new(PressGate::new());
static LAST_STATE: Mutex<Option<CallState>> = Mutex::new(None);
/// Amazon's mute as the Phone page last reported it (window.__VISTA_CALL_MUTED);
/// None until a page reports it (pages before 0.3.7 never do).
static CALL_MUTED: Mutex<Option<bool>> = Mutex::new(None);

/// Amazon's mute as the Phone page last reported it, if it has.
#[cfg_attr(not(windows), allow(dead_code))]
fn call_muted() -> Option<bool> {
    *CALL_MUTED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Start both routes. Called once from the app's setup.
pub fn start(app: &AppHandle) {
    use tauri::Manager;
    if let Ok(dir) = app.path().app_local_data_dir() {
        let _ = fs::create_dir_all(&dir);
        let _ = LOG_PATH.set(dir.join("headset.log"));
    }
    log(format!(
        "start: Vista Platform {} (headset button)",
        env!("CARGO_PKG_VERSION")
    ));
    #[cfg(windows)]
    {
        hid::start(app.clone());
        if CALL_CONTROL_EXPERIMENT {
            call_control::start(app.clone());
        }
    }
}

/// Whether the Windows Bluetooth (CallControl) experiment runs. The owner
/// asked for it in the test build (2026-11-20). OFF since 0.3.6 (owner
/// 2026-12-03: "turn off the bluetooth experiment"): it was never tried on a
/// front-desk computer, and it reads a Bluetooth hang-up as declining a ringing
/// call. The code stays for a later desk test; USB phones and adapters (HID)
/// are unaffected.
#[cfg(windows)]
const CALL_CONTROL_EXPERIMENT: bool = false;

/// VISTA's call state changed (or may have): bring the headsets' lights and
/// the Bluetooth call indication in step. Cheap when nothing changed — the
/// shell calls it from every pop-up refresh.
pub fn sync(state: CallState) {
    {
        let mut last = LAST_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if *last == Some(state) {
            return;
        }
        *last = Some(state);
    }
    log(format!(
        "state: ringing={} active={}",
        state.ringing, state.active
    ));
    #[cfg(windows)]
    {
        hid::on_state(state);
        if CALL_CONTROL_EXPERIMENT {
            call_control::on_state(state);
        }
    }
}

/// The Phone page reported Amazon's mute (window.__VISTA_CALL_MUTED, the
/// __call_muted__ sentinel; lib.rs decide_new_window). Every connected
/// headset's mute is SET to it while VISTA's call is live there, and its Mute
/// light follows: mute and unmute clicked on screen show on the phone, and the
/// page's echo of a mute this headset asked for changes nothing (no loop).
/// Between calls only the value is kept, for the next call's start
/// (logic::mute_at_start). Cheap: the HID work runs on the control thread.
pub fn set_call_muted(muted: bool) {
    let before = CALL_MUTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(muted);
    log(format!(
        "page: call muted={muted}{}",
        if before == Some(muted) { " (unchanged)" } else { "" }
    ));
    #[cfg(windows)]
    {
        hid::on_call_muted(muted);
    }
}

/// A press arrived from `source`: through the gate, then to the main thread,
/// where the shell gives it to the Phone tab (crate::on_headset_press). A
/// cradle's Hangup is never held back by the answer press before it
/// (PressGate::allow_press).
#[cfg_attr(not(windows), allow(dead_code))]
fn fire(app: &AppHandle, press: Press, source: &str) {
    let allowed = GATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .allow_press(press, Instant::now());
    if !allowed {
        log(format!(
            "press {press:?} from {source}: ignored (same press)"
        ));
        return;
    }
    log(format!("press {press:?} from {source}"));
    crate::later(app, move |app| crate::on_headset_press(app, press));
}

/// The headset's own mute control changed the call's mute during a live call
/// (0.3.7): the shell asks the Phone tab(s) to mute or unmute Amazon too
/// (crate::on_headset_mute, logic::mute_script). An older page without the
/// hook keeps only the light, as 0.3.6 did.
#[cfg_attr(not(windows), allow(dead_code))]
fn mute_to_page(app: &AppHandle, on: bool, source: &str) {
    log(format!(
        "mute {} from {source}: to the Phone page",
        if on { "on" } else { "off" }
    ));
    crate::later(app, move |app| crate::on_headset_mute(app, on));
}

// ─── Route 1: USB headset adapters (HID Telephony) ──────────────────

#[cfg(windows)]
mod hid {
    use super::{
        classify_hook, fire, has_phone_keypad, lights_for, log, mute_at_start, mute_to_page,
        Buttons, CallState, Carries, HookKind, Lights, Press, BUSY_PAIR, TEL_DROP, TEL_FLASH,
        TEL_HOOK_SWITCH, TEL_LINE_BUSY_TONE, TEL_PHONE_MUTE,
    };
    use std::collections::{HashMap, HashSet};
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use tauri::AppHandle;
    use windows::core::PCWSTR;
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW,
        CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CR_SUCCESS,
    };
    use windows::Win32::Devices::HumanInterfaceDevice::{
        HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetPreparsedData,
        HidD_GetProductString, HidD_SetOutputReport, HidP_GetButtonCaps, HidP_GetCaps,
        HidP_GetUsages, HidP_GetUsagesEx, HidP_InitializeReportForID, HidP_Input,
        HidP_MaxUsageListLength, HidP_Output, HIDD_ATTRIBUTES, HIDP_BUTTON_CAPS, HIDP_CAPS,
        HIDP_REPORT_TYPE, HIDP_STATUS_SUCCESS, PHIDP_PREPARSED_DATA, USAGE_AND_PAGE,
    };
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, NTSTATUS};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    const PAGE_LED: u16 = 0x08;
    const PAGE_TELEPHONY: u16 = 0x0B;
    const TEL_PHONE: u16 = 0x01;
    const TEL_HEADSET: u16 = 0x05;
    const LED_MUTE: u16 = 0x09;
    const LED_OFF_HOOK: u16 = 0x17;
    const LED_RING: u16 = 0x18;
    const RESCAN: Duration = Duration::from_secs(3);
    /// How long after a press the headset's lights are re-asserted.
    const RESYNC: Duration = Duration::from_millis(2000);

    // HidP_SetUsages writes into the report buffer; windows-rs 0.61 types that
    // buffer as a shared slice, so it gets its own binding with a mutable one.
    #[link(name = "hid", kind = "raw-dylib")]
    extern "system" {
        #[link_name = "HidP_SetUsages"]
        fn hidp_set_usages(
            report_type: HIDP_REPORT_TYPE,
            usage_page: u16,
            link_collection: u16,
            usage_list: *mut u16,
            usage_length: *mut u32,
            preparsed: PHIDP_PREPARSED_DATA,
            report: *mut u8,
            report_length: u32,
        ) -> NTSTATUS;
    }

    /// An owned Win32 handle (closed on drop).
    struct Handle(HANDLE);
    // SAFETY: a file handle is a process-wide kernel object reference; the
    // HID calls made on it are thread-safe.
    unsafe impl Send for Handle {}
    unsafe impl Sync for Handle {}
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: we own the handle and close it exactly once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// Preparsed report descriptor (freed on drop).
    struct Preparsed(PHIDP_PREPARSED_DATA);
    unsafe impl Send for Preparsed {}
    unsafe impl Sync for Preparsed {}
    impl Drop for Preparsed {
        fn drop(&mut self) {
            // SAFETY: obtained from HidD_GetPreparsedData, freed once.
            unsafe {
                let _ = HidD_FreePreparsedData(self.0);
            }
        }
    }

    /// Where one input usage lives.
    #[derive(Clone, Copy, Debug)]
    struct InputAt {
        report_id: u8,
        absolute: bool,
    }

    /// One output report that carries some of our lights.
    #[derive(Clone, Copy, Debug)]
    struct OutputAt {
        report_id: u8,
        ring: bool,
        off_hook: bool,
        mute: bool,
    }

    struct DevState {
        /// Hook tracker, the headset's own mute, button memory.
        buttons: Buttons,
        /// The lights last set (None: never set since opened = all off).
        lights: Option<Lights>,
        state: CallState,
        /// What each input report last showed, so the log keeps only changes.
        logged: HashMap<u8, String>,
    }

    struct Device {
        path: String,
        name: String,
        opened: Instant,
        read: Handle,
        /// None: Windows let us read the headset but not set its lights.
        write: Option<Handle>,
        pre: Preparsed,
        caps: HIDP_CAPS,
        hook: Option<InputAt>,
        /// How its Hook Switch reads (logic::classify_hook), for the log.
        hook_kind: HookKind,
        mute: Option<InputAt>,
        busy: Option<InputAt>,
        drop: Option<InputAt>,
        flash: Option<InputAt>,
        outputs: Vec<OutputAt>,
        st: Mutex<DevState>,
    }

    /// What the control thread is told.
    enum Msg {
        /// VISTA's call state (headset::sync).
        State(CallState),
        /// Amazon's mute, as the Phone page reported it (set_call_muted).
        Muted(bool),
    }

    static DEVICES: Mutex<Vec<Arc<Device>>> = Mutex::new(Vec::new());
    static TX: OnceLock<Mutex<mpsc::Sender<Msg>>> = OnceLock::new();
    /// The headset's own mute during the current call, by device path, so a
    /// headset re-detected mid-call (unplug, wake) is never un-muted by us.
    static MUTE_BY_PATH: Mutex<Option<HashMap<String, bool>>> = Mutex::new(None);
    /// Headsets whose reads failed right after opening: left alone a while.
    static COOLDOWN: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

    fn remembered_mute(path: &str) -> bool {
        MUTE_BY_PATH
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|m| m.get(path).copied())
            .unwrap_or(false)
    }

    fn remember_mute(path: &str, mute: Option<bool>) {
        let mut guard = MUTE_BY_PATH.lock().unwrap_or_else(|e| e.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        match mute {
            Some(m) => {
                map.insert(path.to_string(), m);
            }
            None => {
                map.remove(path);
            }
        }
    }

    pub fn start(app: AppHandle) {
        let (tx, rx) = mpsc::channel::<Msg>();
        let _ = TX.set(Mutex::new(tx));
        let _ = std::thread::Builder::new()
            .name("headset-hid".into())
            .spawn(move || control(app, rx));
    }

    fn send(msg: Msg) {
        if let Some(tx) = TX.get() {
            let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(msg);
        }
    }

    pub fn on_state(state: CallState) {
        send(Msg::State(state));
    }

    pub fn on_call_muted(muted: bool) {
        send(Msg::Muted(muted));
    }

    fn open_devices() -> Vec<Arc<Device>> {
        DEVICES.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The control thread: applies call states and the page's mute to every
    /// open headset and looks for newly plugged-in ones every few seconds.
    fn control(app: AppHandle, rx: mpsc::Receiver<Msg>) {
        let mut current = CallState::default();
        let mut not_headsets: HashSet<String> = HashSet::new();
        let mut warned: HashSet<String> = HashSet::new();
        let mut last_scan: Option<Instant> = None;
        loop {
            match rx.recv_timeout(RESCAN) {
                Ok(Msg::State(mut state)) => {
                    // The page's signals arrive in bursts (a ring starts as
                    // "call active" a moment before "ringing"): act on the
                    // state once it has held still for STATE_SETTLE. A mute
                    // report that arrives meanwhile goes on after the state,
                    // so the new state's mute reset can't undo it.
                    let mut muted: Option<bool> = None;
                    while let Ok(next) = rx.recv_timeout(super::STATE_SETTLE) {
                        match next {
                            Msg::State(s) => state = s,
                            Msg::Muted(m) => muted = Some(m),
                        }
                    }
                    if state != current {
                        current = state;
                        for dev in open_devices() {
                            apply(&dev, state);
                        }
                    }
                    if let Some(m) = muted {
                        for dev in open_devices() {
                            set_muted(&dev, m);
                        }
                    }
                }
                Ok(Msg::Muted(m)) => {
                    for dev in open_devices() {
                        set_muted(&dev, m);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if last_scan.is_none_or(|t| t.elapsed() >= RESCAN) {
                last_scan = Some(Instant::now());
                scan(&app, &mut not_headsets, &mut warned, current);
            }
        }
    }

    /// Bring one headset's lights in step with VISTA's call state.
    fn apply(dev: &Device, state: CallState) {
        let now = Instant::now();
        let mut st = dev.st.lock().unwrap_or_else(|e| e.into_inner());
        if state != st.state {
            // The call is ours while VISTA's call is live. Any other new
            // state ends that, including a ring that ended after this handset
            // lifted to answer it but never connected: putting the handset
            // down then is no hang-up press (logic::HookTracker).
            st.buttons.hook.call_live(state.active, now);
            // Every ring and every call starts unmuted (unless the Phone page
            // last reported Amazon muted: mute_at_start); a held Line Busy
            // Tone press has nothing left to reject.
            st.buttons.new_state();
            let mute = mute_at_start(state, super::call_muted());
            st.buttons.mute = mute;
            remember_mute(&dev.path, if mute { Some(true) } else { None });
        }
        st.state = state;
        let lights = lights_for(state, st.buttons.mute);
        write_lights(dev, &mut st, lights, false);
    }

    /// The Phone page reported Amazon's mute: SET this headset's mute to it
    /// while VISTA's call is live here, and write the Mute light if it
    /// changed. Between calls nothing changes.
    fn set_muted(dev: &Device, muted: bool) {
        let mut st = dev.st.lock().unwrap_or_else(|e| e.into_inner());
        let state = st.state;
        if !st.buttons.set_mute_from_call(muted, state) {
            return; // no live call here, or already so (a press's echo)
        }
        remember_mute(&dev.path, Some(muted));
        log(format!(
            "{}: mute {} (the Phone page's mute)",
            dev.name,
            if muted { "on" } else { "off" }
        ));
        let lights = lights_for(state, muted);
        write_lights(dev, &mut st, lights, false);
    }

    /// Set the headset's lights. `force` sends them even when unchanged: a
    /// re-assert after a press, so a headset that flipped its own hook state
    /// (a press the page didn't act on) comes back in step with VISTA. While
    /// VISTA is idle and has set nothing, nothing is sent: another app (Teams)
    /// may be using the headset, and an all-off report could cut its call.
    fn write_lights(dev: &Device, st: &mut DevState, lights: Lights, force: bool) {
        let before = st.lights.unwrap_or_default();
        let idle = Lights::default();
        if lights == before && (!force || lights == idle) {
            return;
        }
        let Some(write) = dev.write.as_ref().filter(|_| !dev.outputs.is_empty()) else {
            // No lights to set: VISTA's call state still tells the hook
            // tracker what a "catching up" report would look like.
            st.lights = Some(lights);
            st.buttons.hook.sent(lights.off_hook);
            return;
        };
        let len = dev.caps.OutputReportByteLength as usize;
        let mut any_ok = false;
        for out in &dev.outputs {
            let mut buf = vec![0u8; len];
            // SAFETY: buffer sized OutputReportByteLength; preparsed data alive.
            let init = unsafe {
                HidP_InitializeReportForID(HidP_Output, out.report_id, dev.pre.0, &mut buf)
            };
            if init != HIDP_STATUS_SUCCESS {
                log(format!(
                    "{}: output report {} init failed {:#x}",
                    dev.name, out.report_id, init.0
                ));
                continue;
            }
            let mut on: Vec<u16> = Vec::new();
            if out.ring && lights.ring {
                on.push(LED_RING);
            }
            if out.off_hook && lights.off_hook {
                on.push(LED_OFF_HOOK);
            }
            if out.mute && lights.mute {
                on.push(LED_MUTE);
            }
            if !on.is_empty() {
                let mut n = on.len() as u32;
                // SAFETY: valid buffers; the routine writes within `len` bytes.
                let set = unsafe {
                    hidp_set_usages(
                        HidP_Output,
                        PAGE_LED,
                        0,
                        on.as_mut_ptr(),
                        &mut n,
                        dev.pre.0,
                        buf.as_mut_ptr(),
                        len as u32,
                    )
                };
                if set != HIDP_STATUS_SUCCESS {
                    log(format!("{}: set lights failed {:#x}", dev.name, set.0));
                }
            }
            // SAFETY: the write handle is open; buffer is a whole report.
            if unsafe { HidD_SetOutputReport(write.0, buf.as_ptr().cast(), len as u32) } {
                any_ok = true;
                continue;
            }
            let first = windows::core::Error::from_win32().message();
            // Some adapters take output reports only on their interrupt
            // endpoint (SET_REPORT is optional): the same report via WriteFile.
            // SAFETY: synchronous write of a whole report on our own handle.
            match unsafe { WriteFile(write.0, Some(&buf), None, None) } {
                Ok(()) => any_ok = true,
                Err(e) => log(format!(
                    "{}: lights not accepted (report {}): {first}; {}",
                    dev.name,
                    out.report_id,
                    e.message()
                )),
            }
        }
        if !any_ok {
            return; // nothing changed on the headset: keep what we knew
        }
        log(format!(
            "{}: lights ring={} off_hook={} mute={}",
            dev.name, lights.ring, lights.off_hook, lights.mute
        ));
        st.buttons.hook.sent(lights.off_hook);
        st.lights = Some(lights);
    }

    /// Every HID interface path present right now.
    fn hid_paths() -> Vec<Vec<u16>> {
        // SAFETY: plain Win32 queries with buffers we size from the API.
        unsafe {
            let guid = HidD_GetHidGuid();
            for _ in 0..3 {
                let mut len = 0u32;
                if CM_Get_Device_Interface_List_SizeW(
                    &mut len,
                    &guid,
                    PCWSTR::null(),
                    CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
                ) != CR_SUCCESS
                    || len <= 1
                {
                    return Vec::new();
                }
                let mut buf = vec![0u16; len as usize];
                if CM_Get_Device_Interface_ListW(
                    &guid,
                    PCWSTR::null(),
                    &mut buf,
                    CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
                ) != CR_SUCCESS
                {
                    continue; // the list changed between the two calls
                }
                return buf
                    .split(|&c| c == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        let mut v = s.to_vec();
                        v.push(0);
                        v
                    })
                    .collect();
            }
            Vec::new()
        }
    }

    fn open(path: &[u16], access: u32) -> Option<Handle> {
        // SAFETY: `path` is NUL-terminated UTF-16.
        unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
            .ok()
            .map(Handle)
        }
    }

    /// What one HID path turned out to be.
    enum Inspect {
        /// Not a telephony headset collection: never looked at again.
        NotHeadset,
        /// A headset (or a device not ready yet) that could not be opened
        /// now: tried again on the next scan.
        Unavailable,
        Found(Box<Device>),
    }

    fn scan(
        app: &AppHandle,
        not_headsets: &mut HashSet<String>,
        warned: &mut HashSet<String>,
        current: CallState,
    ) {
        let open_paths: HashSet<String> = DEVICES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|d| d.path.clone())
            .collect();
        let cooling: HashSet<String> = {
            let mut guard = COOLDOWN.lock().unwrap_or_else(|e| e.into_inner());
            let map = guard.get_or_insert_with(HashMap::new);
            map.retain(|_, until| *until > Instant::now());
            map.keys().cloned().collect()
        };
        for path in hid_paths() {
            let key = String::from_utf16_lossy(&path[..path.len() - 1]).to_lowercase();
            if open_paths.contains(&key) || not_headsets.contains(&key) || cooling.contains(&key) {
                continue;
            }
            match inspect(&path, &key, warned) {
                Inspect::Found(dev) => {
                    warned.remove(&key);
                    let dev: Arc<Device> = Arc::from(dev);
                    log(describe(&dev));
                    {
                        // Seen mid-call (a replug, a wake): it keeps the mute
                        // the person chose (Amazon's, once the Phone page
                        // reports it), and the state of the call.
                        let mut st = dev.st.lock().unwrap_or_else(|e| e.into_inner());
                        st.buttons.hook.assume(current.active);
                        st.state = current;
                        st.buttons.mute = current.active
                            && super::call_muted().unwrap_or_else(|| remembered_mute(&key));
                        if current.active {
                            st.buttons.hook.call_live(true, Instant::now());
                            let lights = lights_for(current, st.buttons.mute);
                            write_lights(&dev, &mut st, lights, false);
                        } else if current.ringing {
                            let lights = lights_for(current, false);
                            write_lights(&dev, &mut st, lights, false);
                        }
                    }
                    DEVICES
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(dev.clone());
                    let app = app.clone();
                    let _ = std::thread::Builder::new()
                        .name("headset-hid-read".into())
                        .spawn(move || read_loop(app, dev));
                }
                Inspect::NotHeadset => {
                    not_headsets.insert(key);
                }
                Inspect::Unavailable => {}
            }
        }
    }

    /// Open `path` if it is a telephony headset collection.
    fn inspect(path: &[u16], key: &str, warned: &mut HashSet<String>) -> Inspect {
        // Query with no access first: works on every collection, even ones
        // Windows keeps for itself (keyboards, mice), and touches nothing.
        // A failure here may be a device still being set up: try again later.
        let Some(query) = open(path, 0) else {
            return Inspect::Unavailable;
        };
        let mut pre = PHIDP_PREPARSED_DATA(0);
        // SAFETY: valid handle and out-pointer.
        if !unsafe { HidD_GetPreparsedData(query.0, &mut pre) } {
            return Inspect::Unavailable;
        }
        let pre = Preparsed(pre);
        let mut caps = HIDP_CAPS::default();
        // SAFETY: valid preparsed data and out-pointer.
        if unsafe { HidP_GetCaps(pre.0, &mut caps) } != HIDP_STATUS_SUCCESS {
            return Inspect::Unavailable;
        }
        if caps.UsagePage != PAGE_TELEPHONY
            || !(caps.Usage == TEL_HEADSET || caps.Usage == TEL_PHONE)
        {
            return Inspect::NotHeadset;
        }
        let mut attrs = HIDD_ATTRIBUTES {
            Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        // SAFETY: valid handle and out-pointer.
        let _ = unsafe { HidD_GetAttributes(query.0, &mut attrs) };
        let mut name_buf = [0u16; 128];
        // SAFETY: buffer length given in bytes.
        let product = if unsafe {
            HidD_GetProductString(
                query.0,
                name_buf.as_mut_ptr().cast(),
                (name_buf.len() * 2) as u32,
            )
        } {
            let end = name_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(name_buf.len());
            String::from_utf16_lossy(&name_buf[..end])
        } else {
            String::new()
        };
        let name = format!(
            "{} [{:04x}:{:04x}]",
            if product.is_empty() {
                "headset"
            } else {
                product.trim()
            },
            attrs.VendorID,
            attrs.ProductID
        );
        // Two handles: a ReadFile waiting on one would hold up the lights on
        // the same (synchronous) handle. Reading needs read access only; if
        // Windows refuses the write handle, the button still works unlit.
        let Some(read) = open(path, GENERIC_READ.0) else {
            // Logged once per headset; tried again on every scan.
            if warned.insert(key.to_string()) {
                log(format!(
                    "{name}: found, but Windows would not open it (another app may hold it); trying again"
                ));
            }
            return Inspect::Unavailable;
        };
        let write = open(path, GENERIC_READ.0 | GENERIC_WRITE.0);
        if write.is_none() {
            log(format!(
                "{name}: its lights can't be set (no write access); the button still works"
            ));
        }
        let inputs = button_caps(HidP_Input, caps.NumberInputButtonCaps, &pre);
        let outputs = button_caps(HidP_Output, caps.NumberOutputButtonCaps, &pre);
        let find = |page: u16, usage: u16| {
            inputs
                .iter()
                .find(|c| c.UsagePage == page && covers(c, usage))
                .map(|c| InputAt {
                    report_id: c.ReportID,
                    absolute: c.IsAbsolute,
                })
        };
        let mut outs: Vec<OutputAt> = Vec::new();
        for c in outputs.iter().filter(|c| c.UsagePage == PAGE_LED) {
            let at = match outs.iter().position(|o| o.report_id == c.ReportID) {
                Some(i) => i,
                None => {
                    outs.push(OutputAt {
                        report_id: c.ReportID,
                        ring: false,
                        off_hook: false,
                        mute: false,
                    });
                    outs.len() - 1
                }
            };
            outs[at].ring |= covers(c, LED_RING);
            outs[at].off_hook |= covers(c, LED_OFF_HOOK);
            outs[at].mute |= covers(c, LED_MUTE);
        }
        outs.retain(|o| o.ring || o.off_hook || o.mute);
        let hook = find(PAGE_TELEPHONY, TEL_HOOK_SWITCH);
        // A desk phone (a dial pad, or the MP45 by USB id) puts its handset
        // on a cradle; a headset's absolute Hook Switch is a toggle. No hook
        // at all: the kind is never used.
        let keypad = has_phone_keypad(|u| {
            inputs
                .iter()
                .any(|c| c.UsagePage == PAGE_TELEPHONY && covers(c, u))
        });
        let hook_kind = hook.map_or(HookKind::default(), |h| {
            classify_hook(h.absolute, keypad, attrs.VendorID, attrs.ProductID)
        });
        Inspect::Found(Box::new(Device {
            path: key.to_string(),
            name,
            opened: Instant::now(),
            read,
            write,
            caps,
            hook,
            hook_kind,
            mute: find(PAGE_TELEPHONY, TEL_PHONE_MUTE),
            busy: find(PAGE_TELEPHONY, TEL_LINE_BUSY_TONE),
            drop: find(PAGE_TELEPHONY, TEL_DROP),
            flash: find(PAGE_TELEPHONY, TEL_FLASH),
            outputs: outs,
            pre,
            st: Mutex::new(DevState {
                buttons: Buttons::with_hook(hook_kind),
                lights: None,
                state: CallState::default(),
                logged: HashMap::new(),
            }),
        }))
    }

    fn covers(c: &HIDP_BUTTON_CAPS, usage: u16) -> bool {
        // SAFETY: the union member is chosen by IsRange, as the API defines.
        unsafe {
            if c.IsRange {
                (c.Anonymous.Range.UsageMin..=c.Anonymous.Range.UsageMax).contains(&usage)
            } else {
                c.Anonymous.NotRange.Usage == usage
            }
        }
    }

    fn button_caps(kind: HIDP_REPORT_TYPE, n: u16, pre: &Preparsed) -> Vec<HIDP_BUTTON_CAPS> {
        if n == 0 {
            return Vec::new();
        }
        let mut caps = vec![HIDP_BUTTON_CAPS::default(); n as usize];
        let mut len = n;
        // SAFETY: buffer of `n` caps, as HidP_GetCaps reported.
        if unsafe { HidP_GetButtonCaps(kind, caps.as_mut_ptr(), &mut len, pre.0) }
            != HIDP_STATUS_SUCCESS
        {
            return Vec::new();
        }
        caps.truncate(len as usize);
        caps
    }

    fn describe(dev: &Device) -> String {
        let at = |a: Option<InputAt>| match a {
            Some(a) => format!(
                "report {}{}",
                a.report_id,
                if a.absolute { "" } else { " (relative)" }
            ),
            None => "-".to_string(),
        };
        let outs: Vec<String> = dev
            .outputs
            .iter()
            .map(|o| {
                format!(
                    "report {}:{}{}{}",
                    o.report_id,
                    if o.ring { " ring" } else { "" },
                    if o.off_hook { " off-hook" } else { "" },
                    if o.mute { " mute" } else { "" }
                )
            })
            .collect();
        // Which hook rule this desk gets (0.3.7): only a cradle hangs up on
        // its own when the handset goes down.
        let rule = match (dev.hook, dev.hook_kind) {
            (None, _) => "",
            (Some(_), HookKind::Cradle) => " = desk phone cradle (handset down hangs up)",
            (Some(_), HookKind::Toggle) => " = headset toggle",
            (Some(_), HookKind::Momentary) => " = headset button",
        };
        format!(
            "found {} (telephony usage {:#04x}; input {} B, output {} B): hook switch {}{}, phone mute {}, line busy {}, drop {}, flash {}; lights [{}]{}",
            dev.name,
            dev.caps.Usage,
            dev.caps.InputReportByteLength,
            dev.caps.OutputReportByteLength,
            at(dev.hook),
            rule,
            at(dev.mute),
            at(dev.busy),
            at(dev.drop),
            at(dev.flash),
            outs.join("; "),
            if dev.write.is_none() { " (lights unavailable)" } else { "" }
        )
    }

    /// One reader per headset, until it is unplugged (or the app exits).
    fn read_loop(app: AppHandle, dev: Arc<Device>) {
        let len = dev.caps.InputReportByteLength as usize;
        let mut buf = vec![0u8; len.max(1)];
        // SAFETY: preparsed data alive for the device's lifetime.
        let max = unsafe { HidP_MaxUsageListLength(HidP_Input, None, dev.pre.0) }.max(1);
        loop {
            let mut n = 0u32;
            // SAFETY: open handle; buffer sized to a whole input report.
            if let Err(e) = unsafe { ReadFile(dev.read.0, Some(&mut buf), Some(&mut n), None) } {
                log(format!("{}: gone ({})", dev.name, e.message()));
                if dev.opened.elapsed() < Duration::from_secs(5) {
                    // Failing straight away: leave it alone for a minute
                    // instead of reopening (and re-logging) it every scan.
                    COOLDOWN
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_or_insert_with(HashMap::new)
                        .insert(dev.path.clone(), Instant::now() + Duration::from_secs(60));
                }
                break;
            }
            if n == 0 {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            on_report(&app, &dev, &mut buf[..n as usize], max);
        }
        DEVICES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|d| !Arc::ptr_eq(d, &dev));
    }

    /// The usages pressed in `report` on the telephony page, or None when
    /// this report doesn't carry that page.
    fn pressed(dev: &Device, report: &mut [u8], max: u32) -> Option<Vec<u16>> {
        let mut list = vec![0u16; max as usize];
        let mut n = max;
        // SAFETY: list sized by HidP_MaxUsageListLength; whole input report.
        let st = unsafe {
            HidP_GetUsages(
                HidP_Input,
                PAGE_TELEPHONY,
                None,
                list.as_mut_ptr(),
                &mut n,
                dev.pre.0,
                report,
            )
        };
        if st != HIDP_STATUS_SUCCESS {
            return None;
        }
        list.truncate(n as usize);
        Some(list)
    }

    /// Every pressed usage in the report, any page, for the log.
    fn all_pressed(dev: &Device, report: &[u8], max: u32) -> String {
        let mut list = vec![USAGE_AND_PAGE::default(); max as usize];
        let mut n = max;
        // SAFETY: list sized by HidP_MaxUsageListLength; whole input report.
        let st = unsafe {
            HidP_GetUsagesEx(
                HidP_Input,
                None,
                list.as_mut_ptr(),
                &mut n,
                dev.pre.0,
                report,
            )
        };
        if st != HIDP_STATUS_SUCCESS {
            return format!("(unparsed {:#x})", st.0);
        }
        list[..n as usize]
            .iter()
            .map(|u| format!("{:02x}:{:02x}", u.UsagePage, u.Usage))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn on_report(app: &AppHandle, dev: &Arc<Device>, report: &mut [u8], max: u32) {
        let report_id = report.first().copied().unwrap_or(0);
        let everything = all_pressed(dev, report, max);
        let tel = pressed(dev, report, max);
        let mine =
            |a: Option<InputAt>| tel.is_some() && a.is_some_and(|a| a.report_id == report_id);
        let now = Instant::now();
        let mut st = dev.st.lock().unwrap_or_else(|e| e.into_inner());
        // The log keeps a report only when it shows something new.
        let changed = st.logged.get(&report_id) != Some(&everything);
        if changed {
            st.logged.insert(report_id, everything.clone());
        }
        let state = st.state;
        let carries = Carries {
            hook: mine(dev.hook),
            mute: mine(dev.mute),
            mute_absolute: dev.mute.is_some_and(|a| a.absolute),
            busy: mine(dev.busy),
            drop: mine(dev.drop),
            flash: mine(dev.flash),
        };
        let out = st
            .buttons
            .report(carries, tel.as_deref().unwrap_or(&[]), state, now);
        // The mute to hand the Phone page (0.3.7), once the lock is let go.
        let mut mute_for_page: Option<bool> = None;
        if out.mute_changed {
            let mute = st.buttons.mute;
            remember_mute(&dev.path, Some(mute));
            // Echo it to the Mute light at once: a Teams-style phone (the
            // MP45) waits for the host's light. Since 0.3.7 the page also
            // mutes Amazon (the MP45 mutes nothing itself, 2026-12-03); the
            // 11-20 design left mute on the headset.
            let lights = lights_for(st.state, mute);
            write_lights(dev, &mut st, lights, false);
            mute_for_page = Some(mute);
        }
        if out.answering {
            // Answering: tell the headset at once, as Teams does. A headset
            // waiting for that answer could otherwise drop back on-hook before
            // the call connects, which would read as a second press.
            let lights = Lights {
                ring: false,
                off_hook: true,
                mute: false,
            };
            write_lights(dev, &mut st, lights, false);
        }
        let presses = out.presses;
        drop(st);
        if changed || !presses.is_empty() {
            log(format!(
                "{}: report {report_id} [{everything}] (ringing={} active={})",
                dev.name, state.ringing, state.active
            ));
        }
        if let Some(on) = mute_for_page {
            mute_to_page(app, on, "usb headset");
        }
        if presses.contains(&Press::Hangup) {
            log(format!(
                "{}: handset down on the call: hang up (no settle, past the gate)",
                dev.name
            ));
        }
        if out.flash {
            log(format!("{}: flash (hold) pressed: not used", dev.name));
        }
        if let Some(note) = out.busy_note {
            log(format!("{}: {note}", dev.name));
        }
        if let Some(at) = out.hold {
            // Line Busy Tone while the call rings: a reject only if the
            // handset doesn't go off-hook with it (Yealink MP45 answering).
            let held = Arc::clone(dev);
            let app = app.clone();
            let _ = std::thread::Builder::new()
                .name("headset-hid-busy".into())
                .spawn(move || {
                    std::thread::sleep(BUSY_PAIR);
                    let mut st = held.st.lock().unwrap_or_else(|e| e.into_inner());
                    let state = st.state;
                    if !st.buttons.busy_expired(at, state) {
                        return; // it came with the handset lifted, or the ring is over
                    }
                    drop(st);
                    log(format!("{}: line busy alone: reject", held.name));
                    fire(&app, Press::Reject, "usb headset");
                });
        }
        if presses.is_empty() {
            return;
        }
        // A press the page doesn't act on (a transfer, a hold, nothing going
        // on) may have flipped the headset's own hook state: put its lights
        // back in step with VISTA shortly after. Not while a call rings: an
        // answer or a pass-on is under way, and the next call state syncs.
        let resync = Arc::clone(dev);
        let _ = std::thread::Builder::new()
            .name("headset-hid-resync".into())
            .spawn(move || {
                std::thread::sleep(RESYNC);
                let mut st = resync.st.lock().unwrap_or_else(|e| e.into_inner());
                if st.state.ringing && !st.state.active {
                    return;
                }
                let lights = lights_for(st.state, st.buttons.mute);
                write_lights(&resync, &mut st, lights, true);
            });
        for press in presses {
            fire(app, press, "usb headset");
        }
    }
}

// ─── Route 2 (experiment): Windows' own Bluetooth (CallControl) ─────

#[cfg(windows)]
mod call_control {
    use super::{fire, log, CallState, Press};
    use std::sync::mpsc;
    use std::sync::{Mutex, OnceLock};
    use tauri::AppHandle;
    use windows::core::HSTRING;
    use windows::Media::Devices::{
        AudioDeviceRole, CallControl, CallControlEventHandler, DialRequestedEventHandler,
        KeypadPressedEventHandler, MediaDevice, RedialRequestedEventHandler,
    };
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    use std::time::Duration;

    static TX: OnceLock<Mutex<mpsc::Sender<CallState>>> = OnceLock::new();

    pub fn start(app: AppHandle) {
        let (tx, rx) = mpsc::channel::<CallState>();
        let _ = TX.set(Mutex::new(tx));
        let _ = std::thread::Builder::new()
            .name("headset-callcontrol".into())
            .spawn(move || run(app, rx));
    }

    pub fn on_state(state: CallState) {
        if let Some(tx) = TX.get() {
            let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(state);
        }
    }

    fn err(e: &windows::core::Error) -> String {
        format!("{:#010x} {}", e.code().0 as u32, e.message())
    }

    /// The Bluetooth hands-free headset Windows uses for calls, if any.
    /// `quiet` skips the per-device lines (the retries after the first look).
    fn find(quiet: bool) -> Option<CallControl> {
        let log = |m: String| {
            if !quiet {
                super::log(m);
            }
        };
        let mut found: Option<CallControl> = None;
        for role in [AudioDeviceRole::Communications, AudioDeviceRole::Default] {
            let name = if role == AudioDeviceRole::Communications {
                "communications"
            } else {
                "default"
            };
            match MediaDevice::GetDefaultAudioRenderId(role) {
                Ok(id) => {
                    match CallControl::FromId(&id) {
                        Ok(cc) => {
                            let ringer = cc
                                .HasRinger()
                                .map(|r| r.to_string())
                                .unwrap_or_else(|e| err(&e));
                            log(format!("callcontrol: {name} speaker device has call control (ringer {ringer})"));
                            if found.is_none() {
                                found = Some(cc);
                            }
                        }
                        Err(e) => log(format!(
                            "callcontrol: {name} speaker device has none ({})",
                            err(&e)
                        )),
                    }
                }
                Err(e) => log(format!(
                    "callcontrol: no {name} speaker device ({})",
                    err(&e)
                )),
            }
        }
        match CallControl::GetDefault() {
            Ok(cc) => {
                log("callcontrol: GetDefault gave one".to_string());
                if found.is_none() {
                    found = Some(cc);
                }
            }
            Err(e) => log(format!("callcontrol: GetDefault gave none ({})", err(&e))),
        }
        found
    }

    /// How often to look again for a Bluetooth headset that wasn't there.
    const RETRY: Duration = Duration::from_secs(15);

    /// Listen to one CallControl. A Bluetooth headset rejects a ring with the
    /// same hang-up command it uses to end a call (Voyager Legend: hold the
    /// call button 2 s, or say "ignore"), so HangUp is a Drop: it passes a
    /// ringing call on and hangs up a live one.
    fn attach(app: &AppHandle, cc: &CallControl) {
        let a = app.clone();
        let _ = cc.AnswerRequested(&CallControlEventHandler::new(move |_| {
            fire(&a, Press::Call, "bluetooth answer");
            Ok(())
        }));
        let a = app.clone();
        let _ = cc.HangUpRequested(&CallControlEventHandler::new(move |_| {
            fire(&a, Press::Drop, "bluetooth hang-up");
            Ok(())
        }));
        let _ = cc.AudioTransferRequested(&CallControlEventHandler::new(|_| {
            log("callcontrol: audio transfer requested (not used)");
            Ok(())
        }));
        let _ = cc.DialRequested(&DialRequestedEventHandler::new(|_, _| {
            log("callcontrol: dial requested (not used)");
            Ok(())
        }));
        let _ = cc.RedialRequested(&RedialRequestedEventHandler::new(|_, _| {
            log("callcontrol: redial requested (not used)");
            Ok(())
        }));
        let _ = cc.KeypadPressed(&KeypadPressedEventHandler::new(|_, _| {
            log("callcontrol: keypad pressed (not used)");
            Ok(())
        }));
        log("callcontrol: listening");
    }

    fn run(app: AppHandle, rx: mpsc::Receiver<CallState>) {
        // SAFETY: initializes COM/WinRT for this thread only (multithreaded).
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let mut prev = CallState::default();
        let mut cc: Option<CallControl> = find(false);
        match &cc {
            Some(c) => attach(&app, c),
            None => log("callcontrol: nothing to use yet (no Bluetooth hands-free headset, or Windows said no); looking again every 15 s and on each ring"),
        }
        let mut token: Option<u64> = None;
        loop {
            // The headset may be off when VISTA starts, or reconnect later:
            // look again every RETRY while there is none.
            let wait = if cc.is_some() {
                Duration::from_secs(3600)
            } else {
                RETRY
            };
            let mut state = match rx.recv_timeout(wait) {
                Ok(s) => s,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if cc.is_none() {
                        cc = find(true);
                        if let Some(c) = &cc {
                            attach(&app, c);
                        }
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            // Act once the page's burst of signals has settled (a ring starts
            // as "call active" a moment before "ringing").
            while let Ok(next) = rx.recv_timeout(super::STATE_SETTLE) {
                state = next;
            }
            if state == prev {
                continue;
            }
            if state.ringing && !state.active && !prev.ringing && token.is_none() {
                // A new ring: (re)find the headset if it wasn't usable.
                if cc.is_none() {
                    cc = find(true);
                    if let Some(c) = &cc {
                        attach(&app, c);
                    }
                }
                // No headset ringer: Amazon's ring already plays in the ear.
                if let Some(c) = &cc {
                    match c.IndicateNewIncomingCall(false, &HSTRING::new()) {
                        Ok(t) => {
                            token = Some(t);
                            log("callcontrol: told Windows a call is ringing");
                        }
                        Err(e) => {
                            log(format!(
                                "callcontrol: ringing not accepted ({}); looking again",
                                err(&e)
                            ));
                            cc = None; // stale (the headset went away): look again next ring
                        }
                    }
                }
            }
            if state.active && !prev.active {
                if let Some(c) = &cc {
                    if token.is_none() {
                        token = c.IndicateNewOutgoingCall().ok();
                    }
                    if let Some(t) = token {
                        match c.IndicateActiveCall(t) {
                            Ok(()) => log("callcontrol: told Windows the call is live"),
                            Err(e) => {
                                log(format!("callcontrol: live call not accepted ({})", err(&e)))
                            }
                        }
                    }
                }
            }
            if !state.ringing && !state.active {
                if let (Some(c), Some(t)) = (&cc, token.take()) {
                    match c.EndCall(t) {
                        Ok(()) => log("callcontrol: told Windows the call is over"),
                        Err(e) => log(format!("callcontrol: end not accepted ({})", err(&e))),
                    }
                }
                token = None;
            }
            prev = state;
        }
    }
}
