//! Headset buttons and lights: the pure rules.
//!
//! Plain data in, decisions out. No Tauri, no Win32, no files and no clock of
//! its own (every function is handed `now`), so all of it runs under
//! `cargo test`: the tests are at the bottom, and CI runs them through
//! `src-tauri/tests/headset_logic.rs`, which includes this file by path (that
//! test binary links nothing of Tauri). The wiring that reads the headsets and
//! talks to the Phone tab is `../headset.rs`.

use std::time::{Duration, Instant};

// ─── What a press is ─────────────────────────────────────────────────

/// A headset button press, before VISTA's call state gives it a meaning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    /// The call button's tap (Hook Switch changed, or the Bluetooth
    /// headset asked to answer or hang up).
    Call,
    /// A dedicated "reject" control (Telephony Line Busy Tone, 0x97): Poly's
    /// 2-second press, if the adapter reports it that way. While a call rings
    /// it is held back BUSY_PAIR first (see BusyHold): Yealink's MP45 sends
    /// the same usage as part of lifting its handset.
    Reject,
    /// Telephony Drop (0x26): "disconnects the active call". Rejects while
    /// ringing, otherwise behaves like the call button.
    Drop,
    /// A desk phone's handset (`HookKind::Cradle`, e.g. Yealink's MP45) went
    /// back down on a call: VISTA's live call, or a ring this handset
    /// answered that hasn't connected yet. Always hangs up, even right after
    /// answering (owner 2026-12-03: "Always hang up"): no settle, and the
    /// press gate never merges it into the answer before it. The page gets
    /// kind 'hangup' (an older page without it gets 'call'). A handset put
    /// down with no call of ours is no press at all, so it never declines a
    /// ring. Headsets never make one, whatever their Hook Switch: their taps
    /// stay call presses with the double-tap guards (owner 2026-12-03).
    Hangup,
}

/// VISTA's call state at this desk, as the shell knows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallState {
    /// A call is ringing at this desk (the pop-up's RINGING).
    pub ringing: bool,
    /// A call is live at this desk (CALL_ACTIVE).
    pub active: bool,
}

/// The headset lights VISTA drives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lights {
    pub ring: bool,
    pub off_hook: bool,
    pub mute: bool,
}

/// The lights for a call state. `mute` is the call's mute as this headset
/// knows it: its own mute control, or Amazon's mute as the Phone page reports
/// it (`Buttons::set_mute_from_call`). Echoed to the Mute light, because a
/// Teams-style phone (Yealink's MP45, hands-on 2026-12-03) mutes nothing
/// itself: it waits for the host to mute and to light the LED. Since 0.3.7
/// the shell also asks the page to mute Amazon (`mute_script`); the 11-20
/// design assumed the headset muted its own microphone, as Poly's do.
pub fn lights_for(state: CallState, mute: bool) -> Lights {
    Lights {
        ring: state.ringing && !state.active,
        off_hook: state.active,
        mute: state.active && mute,
    }
}

/// Two presses closer than this are one press: a button's release, a
/// bounce, or the same press seen by two routes. A cradle's Hangup is the
/// exception (see PressGate).
pub const MIN_GAP: Duration = Duration::from_millis(700);
/// Right after a call of ours goes live, a headset may briefly report on-hook
/// (the tSIP softphone project saw it on Jabra Link adapters). Not a hang-up.
/// Applies to a headset's toggle Hook Switch (`HookKind::Toggle`) only, as it
/// has since 0.3.6. Never to a desk phone's cradle: it also swallowed a
/// handset put down right after answering, which left the call running with
/// the handset on the cradle (owner 2026-12-03: "Always hang up").
pub const SETTLE: Duration = Duration::from_millis(1200);
/// The page's call signals come in bursts: a ring starts as "call active" a
/// moment before "ringing", and a missed ring ends the same way round. The
/// headset hears the state once it has held still this long.
#[cfg_attr(not(windows), allow(dead_code))]
pub const STATE_SETTLE: Duration = Duration::from_millis(250);

/// What a device's Hook Switch is, which decides how its changes read. Set
/// once, when the device is found (`classify_hook`), and logged with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HookKind {
    /// A relative Hook Switch: a press and a release (Poly's call button, as
    /// far as is known; the BT700 hasn't been tried on a desk yet). The press
    /// is a call press; the release is nothing.
    Momentary,
    /// A headset's absolute Hook Switch (Teams-style: Jabra and the like). Its
    /// state follows the Off-Hook light the host sets and flips when the
    /// person taps. A tap is a call press, with the 0.3.6 guards: SETTLE, the
    /// press gate's MIN_GAP and the page's double-tap guard (owner
    /// 2026-12-03: headset buttons keep it).
    #[default]
    Toggle,
    /// A desk phone's handset on a cradle (Yealink's MP45): an absolute Hook
    /// Switch on a device with a phone keypad, or a phone known by USB id.
    /// Putting the handset down on a call of ours is `Press::Hangup`, at once
    /// (owner 2026-12-03: "Always hang up").
    Cradle,
}

/// Desk phones known by USB id (vendor, product), in case a descriptor ever
/// hides the keypad: Yealink MP45 (hands-on 2026-12-03).
#[cfg_attr(not(windows), allow(dead_code))]
pub const KNOWN_CRADLE_PHONES: &[(u16, u16)] = &[(0x6993, 0xB088)];

/// A device's Hook Switch kind, from its report descriptor. A relative Hook
/// Switch is a momentary button. An absolute one is a desk phone's cradle
/// only when the device also has a phone keypad (`has_phone_keypad`) or is a
/// phone known by USB id; the MP45's collection calls itself a Headset (0x05)
/// like any headset's, so the collection can't tell them apart. Every other
/// absolute Hook Switch is a headset's toggle, never a cradle: a headset
/// double-tapped on a ring must not hang up the call it just answered.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn classify_hook(absolute: bool, keypad: bool, vendor: u16, product: u16) -> HookKind {
    if !absolute {
        HookKind::Momentary
    } else if keypad || KNOWN_CRADLE_PHONES.contains(&(vendor, product)) {
        HookKind::Cradle
    } else {
        HookKind::Toggle
    }
}

/// True when the device's input reports carry every Phone Key 0 to 9
/// (`covers`: whether some input button control covers a telephony usage).
/// The MP45 reports its digits so (headset.log 2026-12-03: 0b:b0 to 0b:b8);
/// a headset has no dial pad.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn has_phone_keypad(mut covers: impl FnMut(u16) -> bool) -> bool {
    (TEL_PHONE_KEY_0..=TEL_PHONE_KEY_9).all(|u| covers(u))
}

/// Turns one device's Hook Switch reports into presses.
///
/// Teams-style headsets keep a hook state that follows the Off-Hook light the
/// host sets, and flip it when the person presses. So a change is a press only
/// when the headset now DIFFERS from the light we set; a change that merely
/// catches up with our light (sooner or later, even inside a report about
/// Mute) is not. The worst case is a lost tap, never a call hung up by
/// another button. A momentary (relative) Hook Switch counts its press only,
/// not its release. What a press does is decided by VISTA's call state, never
/// by the bit's value, with one exception: a desk phone's cradle
/// (`HookKind::Cradle`, e.g. Yealink's MP45) going on-hook while a call is
/// ours is `Press::Hangup`, at once (owner 2026-12-03: "Always hang up").
#[derive(Debug, Default)]
pub struct HookTracker {
    last: Option<bool>,
    light: bool,
    /// Set while a call is ours at this desk: VISTA's call is live, or this
    /// device just answered a ring (`Buttons::report`, before VISTA's state
    /// turns live). Cleared when VISTA's state moves on without a live call.
    live_since: Option<Instant>,
    kind: HookKind,
}

impl HookTracker {
    /// `momentary`: the Hook Switch is a relative control (press, release);
    /// otherwise a headset's absolute one (`HookKind::Toggle`). A desk
    /// phone's cradle is `HookTracker::of_kind(HookKind::Cradle)`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(momentary: bool) -> Self {
        Self::of_kind(if momentary {
            HookKind::Momentary
        } else {
            HookKind::Toggle
        })
    }

    pub fn of_kind(kind: HookKind) -> Self {
        HookTracker {
            kind,
            ..Default::default()
        }
    }

    /// What the device is assumed to report right now: on-hook when VISTA
    /// first opens it, so the very first press after the app starts counts.
    pub fn assume(&mut self, off_hook: bool) {
        self.last = Some(off_hook);
    }

    /// The Off-Hook light is now `off_hook`.
    pub fn sent(&mut self, off_hook: bool) {
        self.light = off_hook;
    }

    /// A call is ours (`true`: VISTA's call went live, or this device
    /// answered a ring) or no longer (`false`).
    pub fn call_live(&mut self, live: bool, now: Instant) {
        self.live_since = if live { Some(now) } else { None };
    }

    /// A report carrying the Hook Switch bit arrived: the press it is, if any.
    pub fn report_press(&mut self, off_hook: bool, now: Instant) -> Option<Press> {
        let Some(prev) = self.last else {
            self.last = Some(off_hook);
            return None;
        };
        if prev == off_hook {
            return None; // unchanged: the report was about another control
        }
        match self.kind {
            HookKind::Momentary => {
                // The press, not the release. A second tap right after
                // answering stays a call press: the page's double-tap guard
                // decides it (owner 2026-12-03: headset buttons keep it).
                self.last = Some(off_hook);
                if off_hook {
                    Some(Press::Call)
                } else {
                    None
                }
            }
            HookKind::Toggle => {
                // A headset's toggle: exactly as 0.3.6.
                if off_hook == self.light {
                    // The headset caught up with the light we set: nobody
                    // pressed.
                    self.last = Some(off_hook);
                    return None;
                }
                if let Some(at) = self.live_since {
                    if !off_hook && now.saturating_duration_since(at) < SETTLE {
                        // A glitch right after the call went live (or a
                        // second tap of the answer): keep the state we had,
                        // so the headset returning to off-hook isn't a press.
                        return None;
                    }
                }
                self.last = Some(off_hook);
                Some(Press::Call)
            }
            HookKind::Cradle => {
                self.last = Some(off_hook);
                if !off_hook && self.live_since.is_some() {
                    // The handset put back down while the call is ours: hang
                    // up now, however soon after answering (owner 2026-12-03).
                    return Some(Press::Hangup);
                }
                if off_hook == self.light {
                    // Lifted to take a call answered on screen: catching up
                    // with the light, nobody pressed.
                    return None;
                }
                if !off_hook {
                    // Put down with no call of ours (a ring it didn't answer;
                    // a light that didn't go out): nothing. It never declines
                    // or answers.
                    return None;
                }
                Some(Press::Call)
            }
        }
    }

    /// `report_press` as a yes or no: true when the report is a press of any
    /// kind.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn report(&mut self, off_hook: bool, now: Instant) -> bool {
        self.report_press(off_hook, now).is_some()
    }
}

/// One gate for every press from every route and device.
///
/// Presses closer than MIN_GAP are one press, with one exception: a cradle's
/// `Press::Hangup` is never held back by an earlier press of another kind.
/// Putting the handset back down 300 ms after lifting it to answer is a real
/// hang-up (owner 2026-12-03: "Always hang up"), not the answer's echo. Two
/// Hangups closer than MIN_GAP are still one; a Hangup also counts as the
/// last press, so a bounce right after it is merged.
#[derive(Debug, Default)]
pub struct PressGate {
    last: Option<Instant>,
    last_hangup: Option<Instant>,
}

impl PressGate {
    pub const fn new() -> Self {
        PressGate {
            last: None,
            last_hangup: None,
        }
    }

    /// The gate for a call-button press (every kind but Hangup).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn allow(&mut self, now: Instant) -> bool {
        self.allow_press(Press::Call, now)
    }

    /// True when `press` goes on to the page.
    pub fn allow_press(&mut self, press: Press, now: Instant) -> bool {
        let recent = |t: Option<Instant>| {
            t.is_some_and(|at| now.saturating_duration_since(at) < MIN_GAP)
        };
        if press == Press::Hangup {
            if recent(self.last_hangup) {
                return false;
            }
            self.last_hangup = Some(now);
        } else if recent(self.last) {
            return false;
        }
        self.last = Some(now);
        true
    }
}

// Telephony usages VISTA reads (USB-IF HID Usage Tables 1.5, section 14).
pub const TEL_HOOK_SWITCH: u16 = 0x20;
pub const TEL_FLASH: u16 = 0x21;
pub const TEL_DROP: u16 = 0x26;
pub const TEL_PHONE_MUTE: u16 = 0x2F;
pub const TEL_LINE_BUSY_TONE: u16 = 0x97;
/// Phone Key 0 and Phone Key 9 (0xB0 to 0xB9): a dial pad. Only read to tell
/// a desk phone from a headset (`has_phone_keypad`); a digit is no press.
pub const TEL_PHONE_KEY_0: u16 = 0xB0;
pub const TEL_PHONE_KEY_9: u16 = 0xB9;

/// How long a Line Busy Tone press is held back while a call rings, to see
/// whether the handset goes off-hook with it. Shorter than MIN_GAP, so a
/// held press that does go out is never merged into an earlier one.
pub const BUSY_PAIR: Duration = Duration::from_millis(400);
// Checked when it compiles: a held press that does go out can never land
// inside MIN_GAP of the press it was held behind.
const _: () = assert!(BUSY_PAIR.as_millis() < MIN_GAP.as_millis());

/// What to do with a Line Busy Tone (0x97) press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusyPress {
    /// No call ringing: a reject press now, as before.
    Now,
    /// A call rings: wait BUSY_PAIR, then `BusyHold::expire` decides.
    Hold(Instant),
    /// The handset went off-hook just before it: part of answering.
    Answering,
}

/// Pairs Line Busy Tone with the handset going off-hook.
///
/// Yealink's MP45 USB phone (hands-on 2026-12-03): lifting the handset on a
/// ringing call reports Line Busy Tone alone, then 2 ms later Line Busy Tone
/// plus Hook Switch off-hook, then about 1 s on Hook Switch alone. Read the
/// old way, Line Busy Tone was Poly's "reject" and won over the hook, so
/// lifting the handset passed the call on. Going off-hook is the stronger
/// signal (a phone that turns a call away doesn't pick up), so the two within
/// BUSY_PAIR of each other, in either order or in one report, are one answer.
/// Line Busy Tone with no off-hook still rejects, BUSY_PAIR late.
#[derive(Debug, Default)]
pub struct BusyHold {
    held: Option<Instant>,
    off_hook_at: Option<Instant>,
}

impl BusyHold {
    /// A Line Busy Tone press arrived; `ringing`: a call rings at this desk.
    pub fn press(&mut self, ringing: bool, now: Instant) -> BusyPress {
        if !ringing {
            return BusyPress::Now;
        }
        if self
            .off_hook_at
            .is_some_and(|t| now.saturating_duration_since(t) <= BUSY_PAIR)
        {
            return BusyPress::Answering;
        }
        self.held = Some(now);
        BusyPress::Hold(now)
    }

    /// The hook went off-hook (a press). True when it takes a held Line Busy
    /// Tone press with it: the press answers, and no reject follows.
    pub fn off_hook(&mut self, now: Instant) -> bool {
        self.off_hook_at = Some(now);
        match self.held {
            Some(at) if now.saturating_duration_since(at) <= BUSY_PAIR => {
                self.held = None;
                true
            }
            _ => false,
        }
    }

    /// BUSY_PAIR after `BusyPress::Hold(at)`: true when that press is still
    /// held, so it goes out as a reject now.
    pub fn expire(&mut self, at: Instant) -> bool {
        if self.held == Some(at) {
            self.held = None;
            true
        } else {
            false
        }
    }

    /// VISTA's call state changed (answered, missed, passed on): a held
    /// press has nothing left to reject.
    pub fn clear(&mut self) {
        self.held = None;
    }
}

/// Which of the controls VISTA reads one input report carries.
#[derive(Clone, Copy, Debug, Default)]
pub struct Carries {
    pub hook: bool,
    pub mute: bool,
    /// The Phone Mute control reports its state (on/off), not presses.
    pub mute_absolute: bool,
    pub busy: bool,
    pub drop: bool,
    pub flash: bool,
}

/// What one input report means.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Presses for the page, in order. A Drop comes before a call press, so
    /// when one report carries both while a call rings, passing the call on
    /// wins at the gate (and the report doesn't answer). A Line Busy Tone
    /// press is a Reject here only when no call rings; while one rings it is
    /// held instead (`hold`). A cradle on-hook is a Hangup.
    pub presses: Vec<Press>,
    /// A Line Busy Tone press held back while the call rings: after
    /// BUSY_PAIR, `Buttons::busy_expired` says whether it goes out.
    pub hold: Option<Instant>,
    /// The press answers the ringing call: set Off-Hook at once, as Teams
    /// does, so a headset waiting for that doesn't drop back on-hook.
    pub answering: bool,
    /// The headset's own mute control changed the call's mute (only ever on
    /// a live call): echo it to its light and ask the Phone page to mute or
    /// unmute Amazon too (`mute_script`).
    pub mute_changed: bool,
    /// Flash pressed (Poly's 2-second Mute = hold): logged only.
    pub flash: bool,
    /// What became of a Line Busy Tone press, for the log.
    pub busy_note: Option<&'static str>,
}

/// One headset's buttons, between its reports.
#[derive(Debug)]
pub struct Buttons {
    pub hook: HookTracker,
    /// The call's mute as this headset knows it, during the current call:
    /// its own mute control, or Amazon's mute as the Phone page reported it.
    pub mute: bool,
    mute_bit: bool,
    busy_bit: bool,
    drop_bit: bool,
    flash_bit: bool,
    busy: BusyHold,
}

impl Buttons {
    /// `momentary_hook`: the Hook Switch is a relative control; otherwise a
    /// headset's absolute one (`HookKind::Toggle`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(momentary_hook: bool) -> Self {
        Self::with_hook(if momentary_hook {
            HookKind::Momentary
        } else {
            HookKind::Toggle
        })
    }

    /// The buttons of a device whose Hook Switch is `kind` (`classify_hook`).
    pub fn with_hook(kind: HookKind) -> Self {
        Buttons {
            hook: HookTracker::of_kind(kind),
            mute: false,
            mute_bit: false,
            busy_bit: false,
            drop_bit: false,
            flash_bit: false,
            busy: BusyHold::default(),
        }
    }

    /// One input report: `pressed` is its telephony usages that are on,
    /// `state` VISTA's call state at this desk.
    pub fn report(
        &mut self,
        carries: Carries,
        pressed: &[u16],
        state: CallState,
        now: Instant,
    ) -> Outcome {
        let has = |u: u16| pressed.contains(&u);
        let ringing = state.ringing && !state.active;
        let mut out = Outcome::default();
        if carries.busy {
            let bit = has(TEL_LINE_BUSY_TONE);
            if bit && !self.busy_bit {
                match self.busy.press(ringing, now) {
                    BusyPress::Now => out.presses.push(Press::Reject),
                    BusyPress::Hold(at) => {
                        out.hold = Some(at);
                        out.busy_note = Some("line busy held (is the handset being lifted?)");
                    }
                    BusyPress::Answering => {
                        out.busy_note = Some("line busy came with the handset lifted: answering");
                    }
                }
            }
            self.busy_bit = bit;
        }
        if carries.drop {
            let bit = has(TEL_DROP);
            if bit && !self.drop_bit {
                out.presses.push(Press::Drop);
            }
            self.drop_bit = bit;
        }
        if carries.hook {
            let off_hook = has(TEL_HOOK_SWITCH);
            if let Some(press) = self.hook.report_press(off_hook, now) {
                if press == Press::Call && off_hook && self.busy.off_hook(now) {
                    out.hold = None;
                    out.busy_note = Some("line busy came with the handset lifted: answering");
                }
                out.presses.push(press);
            }
        }
        if carries.flash {
            let bit = has(TEL_FLASH);
            // Poly's 2-second Mute press ("hold" / "switch calls"): logged
            // only. Holding a call from the headset is not a VISTA feature.
            out.flash = bit && !self.flash_bit;
            self.flash_bit = bit;
        }
        if carries.mute {
            let bit = has(TEL_PHONE_MUTE);
            // Mute only means something on a live call; between calls it is
            // ignored (every call starts unmuted).
            if state.active {
                let before = self.mute;
                if bit != self.mute_bit {
                    if carries.mute_absolute {
                        // An on/off control: its new state, when it changes.
                        // Only a change counts, so a later report about
                        // another control can't undo a mute set from the
                        // screen (set_mute_from_call).
                        self.mute = bit;
                    } else if bit {
                        self.mute = !self.mute; // the press, not its release
                    }
                }
                out.mute_changed = self.mute != before;
            }
            self.mute_bit = bit;
        }
        // A Line Busy Tone press is never a Reject while a call rings (it is
        // held instead), so only a Drop in the same report stops an answer.
        if ringing && out.presses.contains(&Press::Call) && !out.presses.contains(&Press::Drop) {
            self.hook.call_live(true, now);
            out.answering = true;
        }
        out
    }

    /// Amazon's mute, as the Phone page reported it (window.__VISTA_CALL_MUTED):
    /// SET, never toggled, and only while the call is live; between calls it
    /// is ignored. True when it changed (the Mute light needs writing). The
    /// page reports every mute, its own and the ones this headset asked for,
    /// so a press comes back here as no change: no loop.
    pub fn set_mute_from_call(&mut self, muted: bool, state: CallState) -> bool {
        if !state.active {
            return false;
        }
        let before = self.mute;
        self.mute = muted;
        before != muted
    }

    /// BUSY_PAIR after a held Line Busy Tone press (`Outcome::hold`): true
    /// when it must go out as a reject now (still held, call still ringing).
    pub fn busy_expired(&mut self, at: Instant, state: CallState) -> bool {
        self.busy.expire(at) && state.ringing && !state.active
    }

    /// VISTA's call state changed: every ring and call starts unmuted, and
    /// a held Line Busy Tone press is dropped. (The shell then applies
    /// `mute_at_start`: Amazon's own mute, once a page reports it.)
    pub fn new_state(&mut self) {
        self.mute = false;
        self.busy.clear();
    }
}

/// A headset's mute when VISTA's call state changes to `state`: unmuted,
/// unless the call is live and the Phone page last reported Amazon muted
/// (`page_mute`; None from a page that doesn't report it). Amazon's mute
/// belongs to the agent, not to one call, so the page's last word holds
/// across calls; the page also unmutes when a call ends and re-sends its
/// mute right after a call goes live, so this only matters when that word
/// arrives before the headset hears the new state (STATE_SETTLE).
pub fn mute_at_start(state: CallState, page_mute: Option<bool>) -> bool {
    state.active && page_mute.unwrap_or(false)
}

/// What a press means right now: "call", "reject" or "hangup", the kinds the
/// page understands. A Drop rejects while ringing and otherwise acts as the
/// call button; a cradle's Hangup is always "hangup" (`press_script` sends
/// it as "call" to a page that doesn't list it).
pub fn press_kind(press: Press, ringing: bool) -> &'static str {
    match press {
        Press::Call => "call",
        Press::Reject => "reject",
        Press::Drop if ringing => "reject",
        Press::Drop => "call",
        Press::Hangup => "hangup",
    }
}

/// The script the shell runs in the Phone tab for a press. The page's own
/// hook decides when it exists (it knows transfers and holds). Pages from
/// before the hook (the web part not deployed yet) still answer and pass on
/// through the pop-up's live hooks; a hang-up needs the page's hook.
///
/// "hangup" (0.3.7) goes only to a page that lists it in the hook's `kinds`
/// property (`__VISTA_HEADSET_BUTTON.kinds = ['call','reject','hangup']`); an
/// older page gets "call", exactly what 0.3.6 sent. The pop-up hooks never
/// see a "hangup": it can only end a call, never answer or pass one on.
pub fn press_script(kind: &str, ringing_contact: Option<&str>) -> String {
    let k = serde_json::Value::String(kind.to_string()).to_string();
    let id = ringing_contact
        .map(|s| serde_json::Value::String(s.to_string()).to_string())
        .unwrap_or_else(|| "null".to_string());
    format!(
        "try{{var w=window,k={k},id={id},f=w.__VISTA_HEADSET_BUTTON;\
if(typeof f==='function'){{\
if(k==='hangup'&&!(Array.isArray(f.kinds)&&f.kinds.indexOf('hangup')>=0)){{k='call'}}\
w.__VISTA_HEADSET_BUTTON(k,id)}}\
else if(id&&k==='call'&&typeof w.__VISTA_ANSWER_CALL==='function'){{w.__VISTA_ANSWER_CALL(id)}}\
else if(id&&k==='reject'&&typeof w.__VISTA_IGNORE_CALL==='function'){{w.__VISTA_IGNORE_CALL(id)}}\
}}catch(e){{}}"
    )
}

/// The script the shell runs in the Phone tab(s) when the headset's mute
/// control changes the call's mute (0.3.7): the page mutes or unmutes Amazon
/// if this desk has a live call, and does nothing otherwise. A page without
/// the hook leaves it at the headset's light, as 0.3.6 did.
pub fn mute_script(on: bool) -> String {
    format!(
        "try{{var w=window;if(typeof w.__VISTA_HEADSET_MUTE==='function'){{w.__VISTA_HEADSET_MUTE({on})}}}}catch(e){{}}"
    )
}

// ─── Tests (the pure parts; the Win32 I/O needs a real headset) ─────

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn first_report_after_assume_counts() {
        let t0 = Instant::now();
        let mut h = HookTracker::new(false);
        h.assume(false);
        assert!(h.report(true, at(t0, 0)), "idle → off-hook is a press");
    }

    #[test]
    fn unknown_start_never_presses() {
        let t0 = Instant::now();
        let mut h = HookTracker::new(false);
        assert!(
            !h.report(true, at(t0, 0)),
            "first report only teaches the state"
        );
        assert!(
            !h.report(false, at(t0, 50)),
            "back to the light (on-hook) is catching up, not a press"
        );
        assert!(h.report(true, at(t0, 100)), "away from the light counts");
    }

    #[test]
    fn unchanged_bit_is_not_a_press() {
        let t0 = Instant::now();
        let mut h = HookTracker::new(false);
        h.assume(false);
        assert!(!h.report(false, at(t0, 10)));
        assert!(h.report(true, at(t0, 20)));
        assert!(
            !h.report(true, at(t0, 30)),
            "a report about another control"
        );
    }

    #[test]
    fn catching_up_with_our_light_is_never_a_press_however_late() {
        let t0 = Instant::now();
        let mut h = HookTracker::new(false);
        h.assume(true); // on a call; the caller hangs up
        h.sent(false);
        assert!(
            !h.report(false, at(t0, 30_000)),
            "the headset following Off-Hook = 0, even 30 s later"
        );
        // A real press later is a press again.
        assert!(h.report(true, at(t0, 40_000)));
    }

    #[test]
    fn a_mute_press_never_hangs_up() {
        // Reviewer's case: VISTA set Off-Hook (call answered on screen); a
        // Teams-style adapter went off-hook without a report. 40 s later the
        // receptionist presses Mute, and that report carries Hook = 1.
        let t0 = Instant::now();
        let mut h = HookTracker::new(false);
        h.assume(false);
        h.call_live(true, at(t0, 0));
        h.sent(true);
        assert!(
            !h.report(true, at(t0, 40_000)),
            "hook = 1 inside a Mute report only catches up with our light"
        );
        assert!(h.report(false, at(t0, 50_000)), "a real tap still hangs up");
    }

    #[test]
    fn on_hook_flicker_right_after_answer_is_ignored() {
        // A headset's toggle Hook Switch, as in 0.3.6 (unchanged in 0.3.7):
        // a brief on-hook within SETTLE of the call going live is a glitch
        // (Jabra Link adapters), not a hang-up.
        let t0 = Instant::now();
        let mut h = HookTracker::new(false);
        h.assume(false);
        assert!(h.report(true, at(t0, 0)), "the answering press");
        h.call_live(true, at(t0, 300));
        h.sent(true);
        assert!(!h.report(false, at(t0, 600)), "flicker within SETTLE");
        assert!(
            !h.report(true, at(t0, 800)),
            "the headset returning to off-hook after the glitch is not a hang-up"
        );
        assert!(
            h.report(false, at(t0, 6000)),
            "a real press later still counts"
        );
    }

    #[test]
    fn a_headset_toggle_never_makes_a_hangup() {
        // Only a desk phone's cradle hangs up on its own. A headset's tap on a
        // live call, past SETTLE, is a call press: the page decides it, with
        // its double-tap guard (owner 2026-12-03: headset buttons keep it).
        let t0 = Instant::now();
        let mut h = HookTracker::of_kind(HookKind::Toggle);
        h.assume(true);
        h.call_live(true, at(t0, 0));
        h.sent(true);
        assert_eq!(h.report_press(false, at(t0, 100)), None, "inside SETTLE: a glitch");
        assert_eq!(h.report_press(false, at(t0, 5000)), Some(Press::Call), "not Hangup");
    }

    #[test]
    fn cradle_on_hook_right_after_answer_hangs_up_at_once() {
        // Until 0.3.6 an on-hook within SETTLE (1.2 s) of the call going live
        // was swallowed as a glitch. Owner 2026-12-03: "Always hang up".
        let t0 = Instant::now();
        let mut h = HookTracker::of_kind(HookKind::Cradle);
        h.assume(false);
        assert_eq!(
            h.report_press(true, at(t0, 0)),
            Some(Press::Call),
            "the answering press"
        );
        h.call_live(true, at(t0, 0));
        h.sent(true);
        assert_eq!(
            h.report_press(false, at(t0, 300)),
            Some(Press::Hangup),
            "300 ms later: hang up"
        );
        assert_eq!(
            h.report_press(true, at(t0, 400)),
            None,
            "lifting it again while the light is still on is not a press"
        );
        assert_eq!(
            h.report_press(false, at(t0, 500)),
            Some(Press::Hangup),
            "down again: hang up again"
        );
    }

    #[test]
    fn cradle_on_hook_with_no_call_of_ours_is_no_press() {
        // A ring this handset didn't answer, or a light that didn't go out:
        // the handset going down never declines (or answers) anything.
        let t0 = Instant::now();
        let mut h = HookTracker::of_kind(HookKind::Cradle);
        h.assume(true); // handset left off the cradle
        h.sent(true); // a light still on, with no call of ours
        assert_eq!(h.report_press(false, at(t0, 0)), None);
        assert!(!h.report(true, at(t0, 10)), "back to the light: catching up");
        let mut idle = HookTracker::of_kind(HookKind::Cradle);
        idle.assume(true);
        assert_eq!(
            idle.report_press(false, at(t0, 0)),
            None,
            "down while idle: catching up"
        );
    }

    #[test]
    fn a_momentary_hook_never_makes_a_hangup() {
        // Poly-style call button (relative Hook Switch): every press is a
        // call press, whatever VISTA's state; the page's double-tap guard
        // (JUST_ANSWERED_MS) still decides a tap right after answering.
        let t0 = Instant::now();
        let mut h = HookTracker::new(true);
        h.assume(false);
        h.call_live(true, at(t0, 0));
        h.sent(true);
        assert_eq!(h.report_press(true, at(t0, 100)), Some(Press::Call));
        assert_eq!(h.report_press(false, at(t0, 200)), None, "the release");
        assert_eq!(h.report_press(true, at(t0, 300)), Some(Press::Call));
    }

    #[test]
    fn hang_up_press_after_settle_counts() {
        let t0 = Instant::now();
        let mut h = HookTracker::new(false);
        h.assume(true);
        h.call_live(true, at(t0, 0));
        h.sent(true);
        assert!(h.report(false, at(t0, 5000)), "a press during the call");
    }

    #[test]
    fn only_an_absolute_hook_on_a_phone_is_a_cradle() {
        let mp45 = (0x6993u16, 0xB088u16);
        let other_yealink = (0x6993u16, 0x0001u16); // a Yealink headset, say
        let jabra = (0x0B0Eu16, 0x0001u16);
        // A relative Hook Switch is a button, whatever else the device has.
        assert_eq!(classify_hook(false, true, mp45.0, mp45.1), HookKind::Momentary);
        assert_eq!(classify_hook(false, false, jabra.0, jabra.1), HookKind::Momentary);
        // An absolute one is a headset's toggle unless the device is a phone.
        assert_eq!(classify_hook(true, false, jabra.0, jabra.1), HookKind::Toggle);
        assert_eq!(
            classify_hook(true, false, other_yealink.0, other_yealink.1),
            HookKind::Toggle,
            "the vendor alone doesn't make a phone"
        );
        assert_eq!(classify_hook(true, true, jabra.0, jabra.1), HookKind::Cradle, "a dial pad");
        assert_eq!(
            classify_hook(true, false, mp45.0, mp45.1),
            HookKind::Cradle,
            "the MP45 by its USB id"
        );
        assert_eq!(HookKind::default(), HookKind::Toggle, "0.3.6's reading");
    }

    #[test]
    fn a_dial_pad_is_every_phone_key_0_to_9() {
        let range = |lo: u16, hi: u16| move |u: u16| (lo..=hi).contains(&u);
        assert!(has_phone_keypad(range(0xB0, 0xB9)), "0 to 9");
        assert!(has_phone_keypad(range(0xB0, 0xBF)), "0 to 9, star, pound, A to D");
        assert!(!has_phone_keypad(range(0xB0, 0xB5)), "a few keys are not a dial pad");
        assert!(!has_phone_keypad(range(0x20, 0x2F)), "a headset's controls");
        assert!(!has_phone_keypad(|_| false));
    }

    #[test]
    fn headset_that_ignores_lights_loses_at_most_one_tap() {
        // A toggle-style headset that never follows the host's light: after a
        // call the caller ended, its hook bit is still "off-hook".
        let t0 = Instant::now();
        let mut h = HookTracker::new(false);
        h.assume(false);
        assert!(h.report(true, at(t0, 0)), "answers");
        h.sent(true);
        h.sent(false); // the caller hung up; the headset kept hook = 1
        assert!(
            !h.report(false, at(t0, 60_000)),
            "first tap of the next ring is lost"
        );
        assert!(h.report(true, at(t0, 61_000)), "the second one answers");
    }

    #[test]
    fn momentary_hook_counts_the_press_not_the_release() {
        let t0 = Instant::now();
        let mut h = HookTracker::new(true);
        h.assume(false);
        assert!(h.report(true, at(t0, 0)), "press");
        assert!(!h.report(false, at(t0, 2000)), "release, even 2 s later");
        assert!(h.report(true, at(t0, 9000)), "the next press");
    }

    #[test]
    fn gate_merges_close_presses() {
        let t0 = Instant::now();
        let mut g = PressGate::default();
        assert!(g.allow(at(t0, 0)));
        assert!(!g.allow(at(t0, 200)), "release / bounce / second route");
        assert!(g.allow(at(t0, 900)));
    }

    #[test]
    fn gate_never_holds_a_hangup_back_behind_the_answer() {
        let t0 = Instant::now();
        let mut g = PressGate::new();
        assert!(g.allow_press(Press::Call, at(t0, 2)), "the lift answers");
        assert!(
            g.allow_press(Press::Hangup, at(t0, 300)),
            "handset back down 300 ms later: hang up (not merged)"
        );
        assert!(
            !g.allow_press(Press::Hangup, at(t0, 350)),
            "a second hang-up within MIN_GAP is the same one"
        );
        assert!(
            !g.allow_press(Press::Call, at(t0, 400)),
            "a bounce right after the hang-up is merged"
        );
        assert!(g.allow_press(Press::Hangup, at(t0, 300 + 700)), "MIN_GAP later: a new one");
        assert!(g.allow_press(Press::Reject, at(t0, 1000 + 700)));
    }

    #[test]
    fn lights_follow_call_state() {
        let ringing = CallState {
            ringing: true,
            active: false,
        };
        let live = CallState {
            ringing: false,
            active: true,
        };
        let idle = CallState::default();
        assert_eq!(
            lights_for(ringing, false),
            Lights {
                ring: true,
                off_hook: false,
                mute: false
            }
        );
        assert_eq!(
            lights_for(live, true),
            Lights {
                ring: false,
                off_hook: true,
                mute: true
            }
        );
        assert_eq!(
            lights_for(idle, true),
            Lights::default(),
            "mute never shows off a call"
        );
        // Never produced by the shell (live = CALL_ACTIVE && !ringing), but if
        // both were ever set the live call wins: no Ring light on a live call.
        assert_eq!(
            lights_for(
                CallState {
                    ringing: true,
                    active: true
                },
                false
            ),
            Lights {
                ring: false,
                off_hook: true,
                mute: false
            }
        );
    }

    #[test]
    fn drop_means_reject_only_while_ringing() {
        assert_eq!(press_kind(Press::Drop, true), "reject");
        assert_eq!(press_kind(Press::Drop, false), "call");
        assert_eq!(press_kind(Press::Call, true), "call");
        assert_eq!(press_kind(Press::Reject, false), "reject");
    }

    #[test]
    fn a_hangup_is_always_kind_hangup() {
        assert_eq!(press_kind(Press::Hangup, false), "hangup");
        assert_eq!(press_kind(Press::Hangup, true), "hangup");
    }

    #[test]
    fn press_script_sends_hangup_only_to_a_page_that_lists_it() {
        let s = press_script("hangup", None);
        assert!(s.contains(r#"k="hangup""#), "{s}");
        assert!(
            s.contains(
                "if(k==='hangup'&&!(Array.isArray(f.kinds)&&f.kinds.indexOf('hangup')>=0)){k='call'}"
            ),
            "an older page gets 'call': {s}"
        );
        assert!(s.contains("f=w.__VISTA_HEADSET_BUTTON;"));
        assert!(s.contains("if(typeof f==='function'){"));
        // The legacy pop-up hooks only ever take 'call' or 'reject', with a
        // ringing contact: a 'hangup' can never reach them.
        assert!(s.contains("else if(id&&k==='call'&&typeof w.__VISTA_ANSWER_CALL==='function')"));
        assert!(s.contains("else if(id&&k==='reject'&&typeof w.__VISTA_IGNORE_CALL==='function')"));
        let ringing = press_script("hangup", Some("c-2"));
        assert!(ringing.contains(r#"id="c-2""#));
    }

    #[test]
    fn mute_script_is_exactly_the_contract() {
        assert_eq!(
            mute_script(true),
            "try{var w=window;if(typeof w.__VISTA_HEADSET_MUTE==='function'){w.__VISTA_HEADSET_MUTE(true)}}catch(e){}"
        );
        assert_eq!(
            mute_script(false),
            "try{var w=window;if(typeof w.__VISTA_HEADSET_MUTE==='function'){w.__VISTA_HEADSET_MUTE(false)}}catch(e){}"
        );
    }

    #[test]
    fn press_script_quotes_and_falls_back() {
        let s = press_script("call", Some("c-1\"x"));
        assert!(s.contains(r#"k="call""#));
        assert!(
            s.contains(r#"id="c-1\"x""#),
            "contact id is JSON-escaped: {s}"
        );
        assert!(s.contains("__VISTA_HEADSET_BUTTON(k,id)"));
        assert!(s.contains("__VISTA_ANSWER_CALL(id)"));
        assert!(s.contains("__VISTA_IGNORE_CALL(id)"));
        let idle = press_script("call", None);
        assert!(idle.contains("id=null"));
    }

    // ── Line Busy Tone + handset (Yealink MP45, hands-on 2026-12-03) ──

    const RING: CallState = CallState {
        ringing: true,
        active: false,
    };
    const LIVE: CallState = CallState {
        ringing: false,
        active: true,
    };
    const IDLE: CallState = CallState {
        ringing: false,
        active: false,
    };
    const LINE_BUSY: u16 = TEL_LINE_BUSY_TONE;
    const HOOK: u16 = TEL_HOOK_SWITCH;
    const MUTE: u16 = TEL_PHONE_MUTE;

    /// What the MP45's telephony collection carries in its report 2.
    fn mp45() -> Carries {
        Carries {
            hook: true,
            mute: true,
            mute_absolute: false,
            busy: true,
            drop: false,
            flash: true,
        }
    }

    /// A freshly found MP45 while VISTA is idle (scan: assume on-hook). Its
    /// absolute Hook Switch sits on a phone with a dial pad: a cradle.
    fn mp45_buttons() -> Buttons {
        assert_eq!(classify_hook(true, true, 0x6993, 0xB088), HookKind::Cradle);
        let mut b = Buttons::with_hook(HookKind::Cradle);
        b.hook.assume(false);
        b
    }

    #[test]
    fn mp45_lifting_the_handset_on_a_ringing_call_answers_it() {
        // The talk-back log, times from the lift (17:59:36.174).
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let first = b.report(mp45(), &[LINE_BUSY], RING, at(t0, 0));
        assert!(first.presses.is_empty(), "no reject yet: {first:?}");
        assert_eq!(first.hold, Some(at(t0, 0)));
        let second = b.report(mp45(), &[LINE_BUSY, HOOK], RING, at(t0, 2));
        assert_eq!(second.presses, vec![Press::Call], "the lift answers");
        assert!(second.answering);
        assert_eq!(second.hold, None);
        assert!(second.busy_note.is_some());
        assert!(
            !b.busy_expired(at(t0, 0), RING),
            "the held line busy never goes out as a reject"
        );
        // Off-Hook light set at once (write_lights), then the call goes live.
        b.hook.sent(true);
        b.new_state();
        b.hook.call_live(true, at(t0, 300));
        let settle = b.report(mp45(), &[HOOK], LIVE, at(t0, 958));
        assert_eq!(settle, Outcome::default(), "line busy letting go is nothing");
        // Six mute presses: on, off, on, off, on, off (the owner watched the light).
        for (i, ms) in [6238u64, 7419, 12761, 15168, 18258, 20533].iter().enumerate() {
            let press = b.report(mp45(), &[HOOK, MUTE], LIVE, at(t0, *ms));
            assert!(press.mute_changed, "press {i}");
            assert!(press.presses.is_empty(), "mute is never a call press");
            assert_eq!(b.mute, i % 2 == 0, "press {i}");
            let release = b.report(mp45(), &[HOOK], LIVE, at(t0, ms + 1));
            assert!(!release.mute_changed, "the release changes nothing");
        }
        // Digits during the call: nothing for VISTA.
        for (ms, key) in [(22310u64, 0xB2u16), (22930, 0xB4), (24269, 0xB9)] {
            let digit = b.report(mp45(), &[HOOK, key], LIVE, at(t0, ms));
            assert!(digit.presses.is_empty());
            let _ = b.report(mp45(), &[HOOK], LIVE, at(t0, ms + 1));
        }
        // Handset back down: the hang-up press.
        let down = b.report(mp45(), &[], LIVE, at(t0, 28280));
        assert_eq!(down.presses, vec![Press::Hangup]);
        assert!(!down.answering);
    }

    /// The 0.3.6 review's quick hang-up, replayed: lift on a ring, VISTA's
    /// state live ~4 ms later, handset back down at `down_ms` while the
    /// headset still sees `seen` (the shell applies a new state only after
    /// STATE_SETTLE). Returns every press that reached the page.
    fn quick_hang_up(down_ms: u64, seen: CallState) -> Vec<Press> {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let mut gate = PressGate::new();
        let mut sent = Vec::new();
        let mut send = |out: Outcome, ms: u64, gate: &mut PressGate| {
            for p in out.presses {
                if gate.allow_press(p, at(t0, ms)) {
                    sent.push(p);
                }
            }
        };
        let first = b.report(mp45(), &[LINE_BUSY], RING, at(t0, 0));
        assert!(first.presses.is_empty());
        send(first, 0, &mut gate);
        let lift = b.report(mp45(), &[LINE_BUSY, HOOK], RING, at(t0, 2));
        assert!(lift.answering);
        b.hook.sent(true); // the answering lights, written at once
        send(lift, 2, &mut gate);
        if seen.active {
            // VISTA's state went live at ~4 ms; the headset hears it.
            b.hook.call_live(true, at(t0, 4));
            b.new_state();
        }
        let down = b.report(mp45(), &[], seen, at(t0, down_ms));
        assert!(!down.answering, "putting it down never answers");
        assert_eq!(down.hold, None, "nor holds a reject");
        send(down, down_ms, &mut gate);
        // The phone repeats nothing, but a stray report changes nothing.
        let again = b.report(mp45(), &[], seen, at(t0, down_ms + 10));
        assert_eq!(again, Outcome::default());
        assert!(!b.busy_expired(at(t0, 0), seen), "the held line busy never rejects");
        sent
    }

    #[test]
    fn mp45_handset_down_1500_ms_after_answering_hangs_up_once() {
        assert_eq!(quick_hang_up(1500, LIVE), vec![Press::Call, Press::Hangup]);
    }

    #[test]
    fn mp45_handset_down_before_vista_turned_live_still_hangs_up() {
        // 300 ms: inside MIN_GAP of the answer, and the headset still sees
        // the ring (the answering contact is still connecting).
        assert_eq!(quick_hang_up(300, RING), vec![Press::Call, Press::Hangup]);
    }

    #[test]
    fn answering_by_lifting_marks_the_call_ours_on_the_hook_tracker() {
        // Before VISTA's state turns live, the lift alone makes the call ours,
        // so the phone's repeat of the hook ~1 s later is not a second press
        // and putting the handset down hangs up.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let _ = b.report(mp45(), &[LINE_BUSY], RING, at(t0, 0));
        let lift = b.report(mp45(), &[LINE_BUSY, HOOK], RING, at(t0, 2));
        assert_eq!(lift.presses, vec![Press::Call]);
        assert_eq!(b.hook.live_since, Some(at(t0, 2)), "the answer set call_live");
        let repeat = b.report(mp45(), &[HOOK], RING, at(t0, 958));
        assert_eq!(repeat, Outcome::default(), "the repeat is no press, no second answer");
        let down = b.report(mp45(), &[], RING, at(t0, 1500));
        assert_eq!(down.presses, vec![Press::Hangup]);
    }

    #[test]
    fn a_ring_that_ends_after_a_lift_without_connecting_leaves_no_call() {
        // The shell clears call_live when VISTA's state moves on without a
        // live call (headset.rs apply): the handset going down then is no press.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let _ = b.report(mp45(), &[LINE_BUSY, HOOK], RING, at(t0, 0));
        b.hook.sent(true);
        // The answer failed; the state went RING → IDLE: apply.
        b.hook.call_live(false, at(t0, 600));
        b.new_state();
        b.hook.sent(false);
        let down = b.report(mp45(), &[], IDLE, at(t0, 5000));
        assert!(down.presses.is_empty(), "{down:?}");
    }

    #[test]
    fn a_poly_style_quick_second_tap_is_unchanged() {
        // Momentary hook, as Poly's call button: the answer, then a second tap
        // inside the old SETTLE window. It stays a call press (never a
        // Hangup): within MIN_GAP the gate merges it, after that the page's
        // double-tap guard (JUST_ANSWERED_MS) ignores it. Unchanged in 0.3.7.
        let t0 = Instant::now();
        let carries = Carries {
            hook: true,
            ..Default::default()
        };
        let mut b = Buttons::new(true);
        b.hook.assume(false);
        let mut gate = PressGate::new();
        let answer = b.report(carries, &[HOOK], RING, at(t0, 0));
        assert_eq!(answer.presses, vec![Press::Call]);
        assert!(answer.answering);
        assert!(gate.allow_press(Press::Call, at(t0, 0)));
        let release = b.report(carries, &[], RING, at(t0, 150));
        assert_eq!(release, Outcome::default(), "the release is nothing");
        b.hook.sent(true);
        b.hook.call_live(true, at(t0, 254));
        b.new_state();
        let tap = b.report(carries, &[HOOK], LIVE, at(t0, 500));
        assert_eq!(tap.presses, vec![Press::Call], "never a Hangup");
        assert!(!gate.allow_press(Press::Call, at(t0, 500)), "merged inside MIN_GAP");
        let _ = b.report(carries, &[], LIVE, at(t0, 600));
        let later = b.report(carries, &[HOOK], LIVE, at(t0, 1100));
        assert_eq!(later.presses, vec![Press::Call], "still a call press for the page");
        assert!(gate.allow_press(Press::Call, at(t0, 1100)));
    }

    /// A Teams-style headset's toggle Hook Switch: absolute, on a device with
    /// no dial pad (scan: assume on-hook while VISTA is idle).
    fn toggle_headset() -> (Buttons, Carries) {
        assert_eq!(classify_hook(true, false, 0x0B0E, 0x0001), HookKind::Toggle);
        let mut b = Buttons::with_hook(HookKind::Toggle);
        b.hook.assume(false);
        let carries = Carries {
            hook: true,
            ..Default::default()
        };
        (b, carries)
    }

    #[test]
    fn a_toggle_headset_double_tapped_on_a_ring_answers_once() {
        // The 0.3.7 review's case: a headset with an absolute Hook Switch is
        // tapped twice on a ring. Tap 1 (0 → 1) answers; tap 2 at 400 ms
        // (1 → 0) must not hang up the call it just answered. A headset is
        // no cradle: SETTLE swallows it, as in 0.3.6, whether or not the
        // headset has heard VISTA's state turn live yet.
        for seen in [RING, LIVE] {
            let t0 = Instant::now();
            let (mut b, carries) = toggle_headset();
            let mut gate = PressGate::new();
            let mut sent = Vec::new();
            let answer = b.report(carries, &[HOOK], RING, at(t0, 0));
            assert!(answer.answering);
            for p in answer.presses {
                if gate.allow_press(p, at(t0, 0)) {
                    sent.push(p);
                }
            }
            b.hook.sent(true); // the answering lights, written at once
            if seen.active {
                b.hook.call_live(true, at(t0, 254));
                b.new_state();
            }
            let second = b.report(carries, &[], seen, at(t0, 400));
            assert_eq!(second, Outcome::default(), "{seen:?}");
            assert_eq!(sent, vec![Press::Call], "{seen:?}: the answer only");
        }
    }

    #[test]
    fn a_toggle_headset_tap_soon_after_an_on_screen_answer_is_never_a_hangup() {
        // Answered on screen; the headset follows the Off-Hook light (1); the
        // receptionist taps "to take it on the headset" about 1 s later
        // (1 → 0). As in 0.3.6: inside SETTLE it is nothing; later it is a
        // call press, which the page's double-tap guard judges. Never a Hangup.
        let t0 = Instant::now();
        let (mut b, carries) = toggle_headset();
        // VISTA's state turned live (headset.rs apply), lights written.
        b.hook.call_live(true, at(t0, 0));
        b.new_state();
        b.hook.sent(true);
        let follow = b.report(carries, &[HOOK], LIVE, at(t0, 50));
        assert_eq!(follow, Outcome::default(), "catching up with the light");
        let tap = b.report(carries, &[], LIVE, at(t0, 1000));
        assert_eq!(tap, Outcome::default(), "inside SETTLE: nothing");
        let back = b.report(carries, &[HOOK], LIVE, at(t0, 1100));
        assert_eq!(back, Outcome::default());
        let later = b.report(carries, &[], LIVE, at(t0, 2000));
        assert_eq!(later.presses, vec![Press::Call], "a call press for the page");
    }

    #[test]
    fn a_fast_phone_sending_line_busy_and_off_hook_together_still_answers() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let out = b.report(mp45(), &[LINE_BUSY, HOOK], RING, at(t0, 0));
        assert_eq!(out.presses, vec![Press::Call]);
        assert!(out.answering);
        assert_eq!(out.hold, None, "nothing left to reject");
    }

    #[test]
    fn off_hook_first_then_line_busy_is_one_answer() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let lift = b.report(mp45(), &[HOOK], RING, at(t0, 0));
        assert_eq!(lift.presses, vec![Press::Call]);
        assert!(lift.answering);
        let busy = b.report(mp45(), &[HOOK, LINE_BUSY], RING, at(t0, 3));
        assert!(busy.presses.is_empty());
        assert_eq!(busy.hold, None, "no reject held after the answer");
    }

    #[test]
    fn line_busy_alone_while_ringing_still_rejects_after_the_hold() {
        // Poly's 2-second press (or the MP45's decline, if it sends one).
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let press = b.report(mp45(), &[LINE_BUSY], RING, at(t0, 0));
        assert!(press.presses.is_empty());
        let at0 = press.hold.expect("held");
        let release = b.report(mp45(), &[], RING, at(t0, 150));
        assert_eq!(release, Outcome::default());
        assert!(b.busy_expired(at0, RING), "BUSY_PAIR later: the reject goes out");
        assert!(!b.busy_expired(at0, RING), "only once");
    }

    #[test]
    fn a_held_line_busy_is_dropped_when_the_ring_ends() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let at0 = b
            .report(mp45(), &[LINE_BUSY], RING, at(t0, 0))
            .hold
            .expect("held");
        // The call was answered on screen (or the caller gave up) meanwhile.
        b.mute = true;
        b.new_state();
        assert!(
            !b.busy_expired(at0, RING),
            "new_state dropped the held press itself (not just the state check)"
        );
        assert!(!b.mute, "and every new state starts unmuted");
        assert!(!b.busy_expired(at0, LIVE));
        let mut b = mp45_buttons();
        let at1 = b
            .report(mp45(), &[LINE_BUSY], RING, at(t0, 0))
            .hold
            .expect("held");
        assert!(!b.busy_expired(at1, IDLE), "no ring left to reject");
    }

    #[test]
    fn line_busy_with_no_call_ringing_is_a_reject_press_at_once() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let out = b.report(mp45(), &[LINE_BUSY], IDLE, at(t0, 0));
        assert_eq!(out.presses, vec![Press::Reject], "as before");
        assert_eq!(out.hold, None);
    }

    #[test]
    fn line_busy_on_a_live_call_is_a_reject_press_at_once() {
        // Not ringing (the call is live): nothing to pair with a lift.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        b.hook.sent(true);
        b.hook.call_live(true, at(t0, 0));
        let out = b.report(mp45(), &[HOOK, LINE_BUSY], LIVE, at(t0, 5000));
        assert_eq!(out.presses, vec![Press::Reject]);
        assert_eq!(out.hold, None);
        assert!(!out.answering);
    }

    #[test]
    fn an_on_hook_during_the_hold_keeps_the_hold() {
        // The handset was left off the cradle (no call of ours); a call rings
        // and Line Busy Tone comes; then the handset goes down. Going down is
        // no press and no lift, so the held press still rejects.
        let t0 = Instant::now();
        let mut b = Buttons::with_hook(HookKind::Cradle);
        b.hook.assume(true);
        let at0 = b
            .report(mp45(), &[HOOK, LINE_BUSY], RING, at(t0, 0))
            .hold
            .expect("held");
        let down = b.report(mp45(), &[], RING, at(t0, 100));
        assert!(down.presses.is_empty(), "{down:?}");
        assert_eq!(down.hold, None);
        assert!(b.busy_expired(at0, RING), "the reject still goes out");
    }

    #[test]
    fn busy_pair_boundaries_are_inclusive() {
        let t0 = Instant::now();
        // Line Busy Tone first, the lift exactly BUSY_PAIR later: one answer.
        let mut h = BusyHold::default();
        assert_eq!(h.press(true, at(t0, 0)), BusyPress::Hold(at(t0, 0)));
        assert!(h.off_hook(at(t0, 400)), "exactly BUSY_PAIR: still the same lift");
        assert!(!h.expire(at(t0, 0)), "taken by the lift");
        // The lift first, Line Busy Tone exactly BUSY_PAIR later: answering.
        let mut h = BusyHold::default();
        assert!(!h.off_hook(at(t0, 0)));
        assert_eq!(h.press(true, at(t0, 400)), BusyPress::Answering);
        // One millisecond past it is too late, either way round.
        let mut h = BusyHold::default();
        assert!(!h.off_hook(at(t0, 0)));
        assert_eq!(h.press(true, at(t0, 401)), BusyPress::Hold(at(t0, 401)));
        // Not ringing: a reject press now, whatever the hook did.
        let mut h = BusyHold::default();
        assert!(!h.off_hook(at(t0, 0)));
        assert_eq!(h.press(false, at(t0, 1)), BusyPress::Now);
    }

    #[test]
    fn busy_pair_is_shorter_than_min_gap() {
        // Also asserted when it compiles (next to BUSY_PAIR).
        assert!(BUSY_PAIR < MIN_GAP);
    }

    #[test]
    fn an_off_hook_after_the_hold_does_not_cancel_the_reject() {
        let t0 = Instant::now();
        let mut h = BusyHold::default();
        assert_eq!(h.press(true, at(t0, 0)), BusyPress::Hold(at(t0, 0)));
        assert!(!h.off_hook(at(t0, 401)), "too late to be the same lift");
        assert!(h.expire(at(t0, 0)));
    }

    #[test]
    fn an_old_off_hook_does_not_swallow_a_later_line_busy() {
        let t0 = Instant::now();
        let mut h = BusyHold::default();
        assert!(!h.off_hook(at(t0, 0)));
        assert_eq!(h.press(true, at(t0, 2000)), BusyPress::Hold(at(t0, 2000)));
        assert_eq!(h.press(true, at(t0, 2000 + 401)), BusyPress::Hold(at(t0, 2401)));
        assert!(!h.expire(at(t0, 2000)), "replaced by the newer press");
        assert!(h.expire(at(t0, 2401)));
    }

    #[test]
    fn mp45_dialing_from_the_phone_is_a_plain_call_press() {
        // Digits typed with the handset down arrive in one burst when it's
        // lifted, then the hook (listener log 17:52:43): no call rings, so
        // it's a call press for the page (which has nothing to do with it).
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        for (i, key) in (0xB0u16..=0xBB).enumerate() {
            let out = b.report(mp45(), &[key], IDLE, at(t0, i as u64));
            assert_eq!(out, Outcome::default());
        }
        let lift = b.report(mp45(), &[HOOK], IDLE, at(t0, 20));
        assert_eq!(lift.presses, vec![Press::Call]);
        assert!(!lift.answering);
        assert_eq!(lift.hold, None);
    }

    #[test]
    fn a_drop_with_the_call_button_in_one_report_still_passes_the_call_on() {
        let t0 = Instant::now();
        let mut b = Buttons::new(false);
        b.hook.assume(false);
        let carries = Carries {
            hook: true,
            drop: true,
            ..Default::default()
        };
        let out = b.report(carries, &[TEL_DROP, HOOK], RING, at(t0, 0));
        assert_eq!(out.presses, vec![Press::Drop, Press::Call]);
        assert!(!out.answering, "the gate keeps the drop");
    }

    #[test]
    fn an_on_off_mute_control_reports_its_own_state() {
        let t0 = Instant::now();
        let mut b = Buttons::new(false);
        b.hook.assume(true);
        let carries = Carries {
            mute: true,
            mute_absolute: true,
            ..Default::default()
        };
        assert!(b.report(carries, &[MUTE], LIVE, at(t0, 0)).mute_changed);
        assert!(b.mute);
        assert!(!b.report(carries, &[MUTE], LIVE, at(t0, 10)).mute_changed);
        assert!(b.report(carries, &[], LIVE, at(t0, 20)).mute_changed);
        assert!(!b.mute);
        assert!(
            !b.report(carries, &[MUTE], IDLE, at(t0, 30)).mute_changed,
            "between calls mute is ignored"
        );
    }

    #[test]
    fn an_on_off_mute_control_does_not_undo_a_screen_mute() {
        let t0 = Instant::now();
        let mut b = Buttons::new(false);
        b.hook.assume(true);
        let carries = Carries {
            hook: true,
            mute: true,
            mute_absolute: true,
            ..Default::default()
        };
        assert!(b.set_mute_from_call(true, LIVE), "muted on screen");
        let other = b.report(carries, &[HOOK], LIVE, at(t0, 10));
        assert!(!other.mute_changed, "a report about another control: still muted");
        assert!(b.mute);
        // The person mutes and unmutes on the headset itself: those count.
        assert!(!b.report(carries, &[HOOK, MUTE], LIVE, at(t0, 20)).mute_changed, "already muted");
        let off = b.report(carries, &[HOOK], LIVE, at(t0, 30));
        assert!(off.mute_changed);
        assert!(!b.mute);
    }

    #[test]
    fn the_page_sets_mute_it_never_toggles_it() {
        let mut b = mp45_buttons();
        assert!(b.set_mute_from_call(true, LIVE));
        assert!(b.mute);
        assert!(!b.set_mute_from_call(true, LIVE), "the same again: no change");
        assert!(b.mute, "SET, not toggled");
        assert!(b.set_mute_from_call(false, LIVE));
        assert!(!b.mute);
        assert!(!b.set_mute_from_call(true, RING), "not while ringing");
        assert!(!b.set_mute_from_call(true, IDLE), "not between calls");
        assert!(!b.mute);
    }

    #[test]
    fn a_mute_press_and_the_pages_echo_do_not_loop() {
        // MP45 mute press (relative 0x2F) on a live call → the shell asks the
        // page to mute (mute_script(true)) → Amazon reports muted → the page
        // calls __VISTA_CALL_MUTED(true) → set_mute_from_call: no change.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        b.hook.sent(true);
        b.hook.call_live(true, at(t0, 0));
        let press = b.report(mp45(), &[HOOK, MUTE], LIVE, at(t0, 1000));
        assert!(press.mute_changed);
        assert!(press.presses.is_empty(), "mute is never a call press");
        assert!(b.mute);
        assert_eq!(
            mute_script(b.mute),
            "try{var w=window;if(typeof w.__VISTA_HEADSET_MUTE==='function'){w.__VISTA_HEADSET_MUTE(true)}}catch(e){}"
        );
        let release = b.report(mp45(), &[HOOK], LIVE, at(t0, 1001));
        assert!(!release.mute_changed);
        assert!(!b.set_mute_from_call(true, LIVE), "the page's echo is no change");
        // Unmuted on screen: the light follows; the next press mutes again.
        assert!(b.set_mute_from_call(false, LIVE));
        let again = b.report(mp45(), &[HOOK, MUTE], LIVE, at(t0, 3000));
        assert!(again.mute_changed);
        assert!(b.mute);
    }

    #[test]
    fn a_new_state_starts_unmuted_unless_amazon_is_muted() {
        assert!(!mute_at_start(LIVE, None), "an older page: unmuted, as before");
        assert!(!mute_at_start(LIVE, Some(false)));
        assert!(mute_at_start(LIVE, Some(true)), "Amazon still muted: the light says so");
        assert!(!mute_at_start(RING, Some(true)), "never while ringing");
        assert!(!mute_at_start(IDLE, Some(true)), "never between calls");
    }

    #[test]
    fn a_report_without_the_controls_changes_nothing() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let out = b.report(Carries::default(), &[LINE_BUSY, HOOK, MUTE], RING, at(t0, 0));
        assert_eq!(out, Outcome::default());
    }
}
