//! Headset buttons and lights: the pure rules.
//!
//! Plain data in, decisions out. No Tauri, no Win32, no files and no clock of
//! its own (every function is handed `now`), so all of it runs under
//! `cargo test`: the tests are at the bottom, and CI runs them through
//! `src-tauri/tests/headset_logic.rs`, which includes this file by path (that
//! test binary links nothing of Tauri). The wiring that reads the headsets and
//! talks to the Phone tab is `../headset.rs`.
//!
//! 0.3.7, second round (owner decisions 2026-12-03, audit of the same day):
//!   * The Mute light changes only when the Phone page confirms Amazon's mute
//!     (C1'): a mute key press asks the page, the light waits for its answer.
//!   * Dial from the phone's keypad (C4, `DialCollector`), keypad tones during
//!     a call (C5), Hold light and lift-to-resume (C6, `Press::Resume`).
//!   * While ringing, Line Busy Tone with the handset up answers (G05); a
//!     device found mid-call never hangs up before it has shown its handset
//!     up (G23); keypad keys are never logged by value (G10,
//!     `usages_for_log`).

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
    /// A desk phone's handset (`HookKind::Cradle`) lifted while the caller is
    /// on hold on VISTA's live call (the Phone page's word,
    /// window.__VISTA_CALL_HELD): the page takes the caller off hold (owner
    /// 2026-12-03: put down on hold keeps the hold, lifting resumes). Kind
    /// 'resume', sent only to a page that lists it in its hook's `kinds`; an
    /// older page gets nothing at all, never 'call' (`press_script`). It goes
    /// through the press gate like any press, and the gate merges a Hangup
    /// that follows it within MIN_GAP: a cradle's bounce can never take a
    /// held caller back and then hang up on them.
    Resume,
}

/// VISTA's call state at this desk, as the shell knows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallState {
    /// A call is ringing at this desk (the pop-up's RINGING).
    pub ringing: bool,
    /// A call is live at this desk (CALL_ACTIVE).
    pub active: bool,
}

impl CallState {
    /// The state the headset shows, from the shell's flags. The Phone page
    /// raises CALL_ACTIVE as soon as a call starts ringing (it guards the
    /// close button and sleep), so a call is live only once it is active AND
    /// no longer ringing here, and not a ring the pop-up's Ignore just let go
    /// (`let_go`, v0.3.8: CALL_ACTIVE is still that ring's until the page's
    /// next call-active signal; reading it as live flashed a desk phone's
    /// Off-Hook light, maybe its speaker).
    pub fn shown(ringing: bool, call_active: bool, let_go: bool) -> Self {
        CallState {
            ringing,
            active: call_active && !ringing && !let_go,
        }
    }
}

/// The headset lights VISTA drives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lights {
    pub ring: bool,
    pub off_hook: bool,
    pub mute: bool,
    /// The Hold light (LED page 0x08, usage 0x20): the caller is on hold on
    /// VISTA's live call (0.3.7, window.__VISTA_CALL_HELD). Set by
    /// `Buttons::lights`; `lights_for` never sets it.
    pub hold: bool,
}

/// The lights for a call state. `mute` is Amazon's mute as the Phone page
/// last confirmed it (`Buttons::set_mute_from_call`). A Teams-style phone
/// (Yealink's MP45, hands-on 2026-12-03) mutes nothing itself: it waits for
/// the host to mute and to light the LED, so the light must say what Amazon
/// really does (0.3.7: the light changes only on the page's confirmation,
/// never on the key press itself; the 11-20 design assumed the headset
/// muted its own microphone, as Poly's do). The Hold light and a desk
/// phone's held-call Off-Hook rule are `Buttons::lights`.
pub fn lights_for(state: CallState, mute: bool) -> Lights {
    Lights {
        ring: state.ringing && !state.active,
        off_hook: state.active,
        mute: state.active && mute,
        hold: false,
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
/// by the bit's value, with two exceptions for a desk phone's cradle
/// (`HookKind::Cradle`, e.g. Yealink's MP45) while a call is ours: going
/// on-hook is `Press::Hangup`, at once (owner 2026-12-03: "Always hang up"),
/// and lifting while the caller is on hold is `Press::Resume`.
///
/// The tracker takes the hook state from every report that carries it, so
/// it re-learns the phone's real state as soon as the phone says anything;
/// the one report a stale state misjudged (Line Busy Tone with the handset
/// already up, as a ring is answered) is the G05 rule in `Buttons::report`.
#[derive(Debug, Default)]
pub struct HookTracker {
    last: Option<bool>,
    light: bool,
    /// Set while a call is ours at this desk: VISTA's call is live, or this
    /// device just answered a ring (`Buttons::report`, before VISTA's state
    /// turns live). Cleared when VISTA's state moves on without a live call.
    live_since: Option<Instant>,
    kind: HookKind,
    /// The caller is on hold on VISTA's live call (the Phone page's word,
    /// window.__VISTA_CALL_HELD; `Buttons::set_held_from_call`): a cradle
    /// lifted now is `Press::Resume`.
    held: bool,
    /// Found during a live call (a replug, a wake: `found(true)`): a cradle's
    /// handset going down is no hang-up until this device has reported its
    /// handset up at least once since (G23). A phone that comes back
    /// reporting on-hook (still booting, or idle after the replug) must never
    /// end the call by itself.
    wait_off_hook: bool,
    /// VISTA is hanging up the call this phone dialled, because its handset
    /// went back down before that call turned live (`Buttons::begin_state`).
    /// Off-Hook stays off meanwhile (`Buttons::lights`), so lifting the
    /// handset again is catching up, never a press.
    dial_hanging_up: bool,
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

    /// What the device is assumed to report right now.
    pub fn assume(&mut self, off_hook: bool) {
        self.last = Some(off_hook);
    }

    /// The device was just found (opened). While VISTA has no live call it is
    /// assumed on-hook, so the very first press after the app starts counts.
    /// Found during a live call (`call_live`: a replug, a wake), its first
    /// report only teaches the hook state, and a cradle hangs up only once
    /// the device has reported its handset up (G23).
    pub fn found(&mut self, call_live: bool) {
        self.last = if call_live { None } else { Some(false) };
        self.wait_off_hook = call_live;
        self.dial_hanging_up = false;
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
        if off_hook {
            // The handset (or headset) has been seen up since it was found.
            self.wait_off_hook = false;
        }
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
                    if self.wait_off_hook {
                        // Found mid-call and never seen up since (G23): the
                        // phone only told us where its handset is.
                        return None;
                    }
                    // The handset put back down while the call is ours: hang
                    // up now, however soon after answering (owner 2026-12-03).
                    // With the caller on hold the page keeps the hold.
                    return Some(Press::Hangup);
                }
                if off_hook && self.held && self.live_since.is_some() {
                    // Lifted while the caller is on hold: take them off hold
                    // (owner 2026-12-03). Ahead of the light check: the
                    // Off-Hook light is off while held with the handset down
                    // (`Buttons::lights`), but even if that write failed, a
                    // lift on a held call is never "catching up".
                    return Some(Press::Resume);
                }
                if off_hook && self.dial_hanging_up {
                    // Lifted again on the call this phone dialled, which is
                    // being hung up because the handset went down before it
                    // turned live: its Off-Hook light was kept off, so this
                    // is catching up, nobody pressed. Whatever the page did
                    // with that hang-up, the handset is up again now.
                    self.dial_hanging_up = false;
                    return None;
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
/// last press, so a bounce right after it is merged. And a Hangup closer
/// than MIN_GAP to a `Press::Resume` is merged into it (0.3.7): the handset
/// just lifted to take a held caller back must never hang up on that caller
/// by its bounce (or by a phone dropping back on-hook before its Off-Hook
/// light came on). The worst case is a call left running with the handset
/// down, which the next lift and put-down ends; never a caller lost.
#[derive(Debug, Default)]
pub struct PressGate {
    last: Option<Instant>,
    last_hangup: Option<Instant>,
    last_resume: Option<Instant>,
}

impl PressGate {
    pub const fn new() -> Self {
        PressGate {
            last: None,
            last_hangup: None,
            last_resume: None,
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
            if recent(self.last_hangup) || recent(self.last_resume) {
                return false;
            }
            self.last_hangup = Some(now);
        } else if recent(self.last) {
            return false;
        } else if press == Press::Resume {
            self.last_resume = Some(now);
        }
        self.last = Some(now);
        true
    }
}

// Telephony usages VISTA reads (USB-IF HID Usage Tables 1.5, section 14).
/// The Telephony usage page.
pub const TELEPHONY_PAGE: u16 = 0x0B;
pub const TEL_HOOK_SWITCH: u16 = 0x20;
pub const TEL_FLASH: u16 = 0x21;
pub const TEL_DROP: u16 = 0x26;
pub const TEL_PHONE_MUTE: u16 = 0x2F;
pub const TEL_LINE_BUSY_TONE: u16 = 0x97;
/// Phone Key 0 and Phone Key 9 (0xB0 to 0xB9): a dial pad. They tell a desk
/// phone from a headset (`has_phone_keypad`), and since 0.3.7 they dial from
/// the phone and send keypad tones (`DialCollector`); a digit is no press.
pub const TEL_PHONE_KEY_0: u16 = 0xB0;
pub const TEL_PHONE_KEY_9: u16 = 0xB9;
/// Phone Key Star (0xBA) and Phone Key Pound (0xBB).
pub const TEL_PHONE_KEY_STAR: u16 = 0xBA;
pub const TEL_PHONE_KEY_POUND: u16 = 0xBB;
/// Phone Key D, the last Phone Key: 0xB0 to 0xBF are all keypad keys, and
/// none of them ever reaches the log by value (G10, `usage_for_log`).
pub const TEL_PHONE_KEY_LAST: u16 = 0xBF;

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
    /// The Phone Keys (a desk phone's dial pad).
    pub keys: bool,
}

/// What the phone's keypad asks of the Phone page (0.3.7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyAction {
    /// Dial this number (only '0' to '9', '*' and '#') from the Phone page
    /// (`dial_script`): typed on the phone while VISTA was idle.
    Dial(String),
    /// Send this key as a keypad tone on VISTA's call (`dtmf_script`).
    Dtmf(char),
}

/// What one input report (or one keypad timer, `Buttons::tick`) means.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Presses for the page, in order. A Drop comes before a call press, so
    /// when one report carries both while a call rings, passing the call on
    /// wins at the gate (and the report doesn't answer). A Line Busy Tone
    /// press is a Reject here only when no call rings; while one rings it is
    /// held instead (`hold`). A cradle on-hook is a Hangup, a cradle lifted
    /// with the caller on hold a Resume.
    pub presses: Vec<Press>,
    /// A Line Busy Tone press held back while the call rings: after
    /// BUSY_PAIR, `Buttons::busy_expired` says whether it goes out.
    pub hold: Option<Instant>,
    /// The press answers the ringing call: set Off-Hook at once, as Teams
    /// does, so a headset waiting for that doesn't drop back on-hook.
    pub answering: bool,
    /// The headset's own mute control asks for this mute on VISTA's call
    /// (C1'): the shell asks the Phone page (`mute_script`) and the Mute
    /// light changes only when the page answers (window.__VISTA_CALL_MUTED,
    /// `Buttons::set_mute_from_call`). With no answer within MUTE_ANSWER it
    /// stays as the page last confirmed (`Buttons::mute_unanswered`).
    pub mute_request: Option<bool>,
    /// Flash pressed (Poly's 2-second Mute = hold): logged only.
    pub flash: bool,
    /// What became of a Line Busy Tone press, for the log.
    pub busy_note: Option<&'static str>,
    /// What the phone's keypad asks of the Phone page, in order.
    pub keys: Vec<KeyAction>,
    /// What the keypad and the handset did, for the log. Fixed texts: never a
    /// digit (G10).
    pub key_notes: Vec<&'static str>,
    /// When `Buttons::tick` must run next (the keypad's timers), if at all.
    pub wake: Option<Instant>,
}

// ─── The phone's keypad (0.3.7: dial from the phone, keypad tones) ───

/// Keys closer together than this are one burst: the phone sending a number
/// it holds. The MP45 sends a number typed with the handset down about 1 ms a
/// key when the handset is lifted or its Call key pressed (headset.log
/// 2026-12-03); nobody presses two keys this fast by hand, and during a call
/// its keys come one per press at human pace.
pub const BURST_GAP: Duration = Duration::from_millis(50);
/// A number is complete when no key has come for this long after its last
/// key: after a burst, or after keys typed with the handset down.
pub const BURST_END: Duration = Duration::from_millis(150);
/// A complete number typed with the handset down dials if the handset is
/// lifted within this of its end.
pub const LIFT_WAIT: Duration = Duration::from_millis(2000);
/// Typed key by key with the handset up: the number dials after this much
/// quiet (or at '#').
pub const SLOW_QUIET: Duration = Duration::from_millis(4000);
/// After the phone starts a dial, call presses are ignored this long: the
/// lift that went with the number (or a bounce of it) must never reach the
/// page as a press that could hang the new call up.
pub const AFTER_DIAL: Duration = Duration::from_millis(3000);
/// A handset put back down after the phone started a dial, before VISTA's
/// call turned live, hangs that call up as soon as it does, if it does within
/// this of the dial (`Buttons::begin_state`). Streams usually shows the new
/// call within a second or two (agent.connect, then onConnecting, then the
/// shell's STATE_SETTLE).
pub const DIAL_CONNECT_WAIT: Duration = Duration::from_millis(10_000);
/// More keys than this is no phone number: dropped, never dialled.
pub const MAX_KEYS: usize = 24;
// Checked when it compiles: a burst always ends after its own keys, and a
// put-down is remembered for at least as long as call presses are ignored.
const _: () = assert!(BURST_GAP.as_millis() < BURST_END.as_millis());
const _: () = assert!(AFTER_DIAL.as_millis() < DIAL_CONNECT_WAIT.as_millis());

// What the keypad did, for headset.log. Fixed texts, never a digit (G10).
pub const NOTE_DIAL: &str = "phone keypad: a number with the handset up: to the Phone page to dial";
pub const NOTE_NOT_LIFTED: &str =
    "phone keypad: a number was typed but the handset was not lifted in time: not dialled";
pub const NOTE_PUT_DOWN: &str =
    "phone keypad: handset put down before the number was dialled: dropped";
pub const NOTE_TOO_LONG: &str = "phone keypad: too many keys for a phone number: not dialled";
pub const NOTE_RINGING: &str = "phone keypad: keys while a call rings: ignored";
pub const NOTE_LIVE_BURST: &str = "phone keypad: a burst of keys during the call: no tones";
pub const NOTE_LIFT_WITH_NUMBER: &str =
    "phone keypad: handset lifted with a number typed: no call press";
pub const NOTE_CALL_AFTER_DIAL: &str = "call press right after a phone dial: ignored";
pub const NOTE_DOWN_AFTER_DIAL: &str =
    "phone keypad: handset put down before the phone's call went through: it is hung up as soon as it does";
pub const NOTE_DIAL_AGAIN: &str =
    "phone keypad: another number right after a phone dial: not dialled";

/// The key a Phone Key usage stands for: '0' to '9', '*' or '#'. Phone Keys
/// A to D (and anything else) are no key for VISTA.
pub fn phone_key_char(usage: u16) -> Option<char> {
    match usage {
        TEL_PHONE_KEY_0..=TEL_PHONE_KEY_9 => {
            char::from_digit(u32::from(usage - TEL_PHONE_KEY_0), 10)
        }
        TEL_PHONE_KEY_STAR => Some('*'),
        TEL_PHONE_KEY_POUND => Some('#'),
        _ => None,
    }
}

/// Turns a desk phone's keypad into a number to dial (C4) and keypad tones
/// (C5).
///
/// While VISTA is idle (nothing ringing, no call), keys are collected
/// whatever the hook bit says:
///   * A burst is a whole number (the phone's own copy of what was typed): it
///     replaces any keys before it, and it is complete BURST_END after its
///     last key. It dials if the handset is up then, or is lifted within
///     LIFT_WAIT.
///   * Keys typed one by one with the handset down, the same: complete
///     BURST_END after the last, dialled on a lift within LIFT_WAIT. A lift
///     while they are still coming completes them too.
///   * Keys typed one by one with the handset up: dialled after SLOW_QUIET
///     of quiet, or at '#'. Putting the handset down first drops them.
///   * '#' ends a number at once ('#' is never dialled), and the rest of its
///     burst is ignored.
///   * The handset lift that goes with a number is no call press, and no call
///     press counts for AFTER_DIAL after the phone starts a dial.
///   * A number complete within AFTER_DIAL of the phone's last dial (its Call
///     key re-sending the number while the first call is still on its way)
///     is never dialled: one dial, never two calls.
///   * The handset put back down after the phone started a dial, before
///     VISTA's call turned live, is remembered: that call is hung up as soon
///     as it turns live (`Buttons::begin_state`, within DIAL_CONNECT_WAIT).
///     Lifting the handset again first undoes it, so a bounce does nothing.
///   * A ring or a call (connecting or live) drops whatever was collected.
///     Nothing is ever queued: a number dials at once or never.
///   * The first report after the device was found only teaches where the
///     handset is (it may have been off the cradle all along): it is a lift
///     only for a number waiting for one, or for a burst.
///
/// During VISTA's call (connecting or live), each key pressed on its own is
/// a keypad tone, BURST_GAP late (to see that no burst follows); a burst
/// during a call sends nothing. While a call rings, keys are nothing. The
/// digits leave only as a `KeyAction` for the Phone page: no note carries
/// one (G10).
#[derive(Debug, Default)]
pub struct DialCollector {
    /// The number collected while VISTA is idle.
    keys: String,
    /// Where the current run of keys began in `keys`: a run that turns out
    /// to be a burst replaces everything before it.
    run_start: usize,
    /// The number holds a burst.
    burst: bool,
    /// The handset was lifted while the number was still coming in (its
    /// "Call"): complete BURST_END after the last key.
    lifted: bool,
    /// More than MAX_KEYS keys: never dialled.
    overflow: bool,
    /// When the last key came (idle or during a call).
    last_key: Option<Instant>,
    /// A complete number typed with the handset down: dialled if the handset
    /// is lifted until then.
    await_lift: Option<Instant>,
    /// The rest of the current burst is ignored (it was dialled, or '#' ended
    /// it).
    skip_run: bool,
    /// The handset as the last report showed it (the Hook Switch bit); None
    /// until a report since the device was found has shown it.
    hook_up: Option<bool>,
    /// When this phone last started a dial.
    dialed_at: Option<Instant>,
    /// That dial has not shown up as VISTA's call yet (no call and no ring
    /// since): a put-down now may be about it.
    dial_waiting: bool,
    /// The handset went back down after that dial, before VISTA's call
    /// turned live (cleared when it is lifted again, or by any new call
    /// state: `take_down_after_dial`).
    down_after_dial: bool,
    /// A keypad tone held back BURST_GAP, to see whether a burst follows.
    tone: Option<(char, Instant)>,
    /// A burst is arriving during the call: its keys are no tones.
    tone_burst: bool,
}

impl DialCollector {
    fn clear_number(&mut self) {
        self.keys.clear();
        self.run_start = 0;
        self.burst = false;
        self.lifted = false;
        self.overflow = false;
        self.await_lift = None;
    }

    fn collecting(&self) -> bool {
        !self.keys.is_empty() || self.overflow
    }

    /// The handset is known to be up (a report since the device was found
    /// showed it so).
    fn up(&self) -> bool {
        self.hook_up == Some(true)
    }

    /// VISTA's call state changed: a ring or a call drops the number being
    /// collected (never queued), any keypad tone still held back, and a
    /// put-down after the last dial (`Buttons::begin_state` reads that one
    /// first). The hook bit, the last key's time and the last dial are kept.
    pub fn new_state(&mut self) {
        self.clear_number();
        self.skip_run = false;
        self.tone = None;
        self.tone_burst = false;
        self.down_after_dial = false;
    }

    /// True for AFTER_DIAL after this phone started a dial.
    pub fn after_dial(&self, now: Instant) -> bool {
        self.dialed_at
            .is_some_and(|t| now.saturating_duration_since(t) < AFTER_DIAL)
    }

    /// The phone's last dial may still be on its way to becoming VISTA's
    /// call: no call or ring since, and within DIAL_CONNECT_WAIT.
    fn dial_pending(&self, now: Instant) -> bool {
        self.dial_waiting
            && self
                .dialed_at
                .is_some_and(|t| now.saturating_duration_since(t) < DIAL_CONNECT_WAIT)
    }

    /// VISTA's call state is changing to `state`: true when the handset went
    /// back down after the phone's dial (and stayed down) and that dial is
    /// recent enough for the new call to be the one it started. Read once:
    /// any new call state forgets the put-down, and a call or a ring means
    /// the dial is no longer waiting (a later put-down is not about it).
    pub fn take_down_after_dial(&mut self, state: CallState, now: Instant) -> bool {
        let down = std::mem::take(&mut self.down_after_dial) && self.dial_pending(now);
        if state.active || state.ringing {
            self.dial_waiting = false;
        }
        down
    }

    /// A keypad key went down (`c`: '0' to '9', '*' or '#'), with VISTA's
    /// call state `state`.
    pub fn key(&mut self, c: char, state: CallState, now: Instant, out: &mut Outcome) {
        let in_burst = self
            .last_key
            .is_some_and(|t| now.saturating_duration_since(t) < BURST_GAP);
        self.last_key = Some(now);
        if state.active {
            // VISTA's call (connecting or live): keypad tones.
            self.clear_number();
            if in_burst {
                // The phone sending a stored number: no tones at all.
                if self.tone.take().is_some() || !self.tone_burst {
                    out.key_notes.push(NOTE_LIVE_BURST);
                }
                self.tone_burst = true;
                return;
            }
            self.tone_burst = false;
            if let Some((prev, _)) = self.tone.take() {
                // Its BURST_GAP is over (a late timer): it goes first.
                out.keys.push(KeyAction::Dtmf(prev));
            }
            self.tone = Some((c, now));
            return;
        }
        self.tone = None;
        if state.ringing {
            self.clear_number();
            if !in_burst {
                out.key_notes.push(NOTE_RINGING);
            }
            return;
        }
        // VISTA idle: a number to dial.
        if self.skip_run {
            if in_burst {
                return;
            }
            self.skip_run = false;
        }
        if c == '#' {
            self.finish(now, now, out);
            self.skip_run = true;
            return;
        }
        // A key after a complete number: the number goes on (or, as a burst,
        // starts over).
        self.await_lift = None;
        if in_burst {
            if self.run_start > 0 {
                self.keys.drain(..self.run_start);
                self.run_start = 0;
                self.overflow = false;
            }
            self.burst = true;
        } else {
            self.run_start = self.keys.len();
        }
        if self.keys.len() >= MAX_KEYS {
            self.overflow = true;
        } else {
            self.keys.push(c);
        }
    }

    /// A report showed the Hook Switch bit (`up`: off-hook). True when this
    /// is a lift that belongs to the number (it was being typed, or this lift
    /// just dialled it): no call press for the page.
    pub fn hook(&mut self, up: bool, state: CallState, now: Instant, out: &mut Outcome) -> bool {
        let before = self.hook_up.replace(up);
        if state.ringing || state.active {
            return false;
        }
        if up {
            // Up (again): a put-down after the phone's dial is undone.
            self.down_after_dial = false;
        } else if before == Some(true) && self.dial_pending(now) {
            // Put back down after the phone started a dial, before VISTA's
            // call turned live: that call is hung up as soon as it does
            // (`Buttons::begin_state`), unless the handset comes back up.
            self.down_after_dial = true;
            out.key_notes.push(NOTE_DOWN_AFTER_DIAL);
        }
        // The first report since the device was found only says where the
        // handset is: it may have been up all along. It is the lift only for
        // a number waiting for one, or for a burst (the phone sends its
        // stored number as the handset goes up).
        let first = before.is_none();
        let rose = up
            && (before == Some(false)
                || (first && (self.await_lift.is_some() || self.burst)));
        let fell = !up && before == Some(true);
        if first && up && !rose && self.collecting() {
            // Up in the report that brought the first key: the handset was
            // already up. The number goes on as typed with the handset up
            // (SLOW_QUIET or '#'), and this report is no call press.
            return true;
        }
        if rose {
            if let Some(until) = self.await_lift {
                if now <= until {
                    self.dial(now, out);
                    return true;
                }
                out.key_notes.push(NOTE_NOT_LIFTED);
                self.clear_number();
                return false;
            }
            if self.collecting() {
                self.lifted = true;
                return true;
            }
            return false;
        }
        if fell && self.collecting() && !self.burst && !self.lifted && self.await_lift.is_none() {
            // Typed key by key with the handset up, then put down: dropped.
            out.key_notes.push(NOTE_PUT_DOWN);
            self.clear_number();
        }
        false
    }

    /// The keypad's timers (`wake`): a keypad tone whose BURST_GAP is over, a
    /// complete number, a lift that never came.
    pub fn tick(&mut self, state: CallState, now: Instant, out: &mut Outcome) {
        if let Some((c, at)) = self.tone {
            if !state.active {
                self.tone = None;
            } else if now.saturating_duration_since(at) >= BURST_GAP {
                self.tone = None;
                out.keys.push(KeyAction::Dtmf(c));
            }
        }
        if state.ringing || state.active {
            self.clear_number();
            return;
        }
        if let Some(until) = self.await_lift {
            if now > until {
                out.key_notes.push(NOTE_NOT_LIFTED);
                self.clear_number();
            }
            return;
        }
        if !self.collecting() {
            return;
        }
        let Some(last) = self.last_key else {
            return;
        };
        let quiet = now.saturating_duration_since(last);
        if quiet < BURST_END {
            return;
        }
        if self.burst || self.lifted || !self.up() {
            self.finish(last + BURST_END, now, out);
        } else if quiet >= SLOW_QUIET {
            self.finish(now, now, out);
        }
    }

    /// When `tick` must run next, if at all.
    pub fn wake(&self) -> Option<Instant> {
        let tone = self.tone.map(|(_, t)| t + BURST_GAP);
        let number = if let Some(until) = self.await_lift {
            Some(until + Duration::from_millis(1))
        } else if !self.collecting() {
            None
        } else {
            let quiet = if self.burst || self.lifted || !self.up() {
                BURST_END
            } else {
                SLOW_QUIET
            };
            self.last_key.map(|t| t + quiet)
        };
        match (tone, number) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// The number is complete (`end`: BURST_END after its last key, or its
    /// '#'): dial now if the handset is up, else wait LIFT_WAIT for a lift.
    fn finish(&mut self, end: Instant, now: Instant, out: &mut Outcome) {
        if self.overflow {
            out.key_notes.push(NOTE_TOO_LONG);
            self.clear_number();
        } else if self.keys.is_empty() {
            self.clear_number();
        } else if self.up() {
            self.dial(now, out);
        } else {
            self.await_lift = Some(end + LIFT_WAIT);
        }
    }

    fn dial(&mut self, now: Instant, out: &mut Outcome) {
        if self.after_dial(now) {
            // The phone's Call key re-sending the number (or another one)
            // while the first dial is still on its way: VISTA's state and the
            // page may not show that call yet, so this would be a second
            // call. C4: dial once, never queue. AFTER_DIAL spans the gap.
            self.clear_number();
            self.skip_run = true;
            out.key_notes.push(NOTE_DIAL_AGAIN);
            return;
        }
        let number = std::mem::take(&mut self.keys);
        self.clear_number();
        self.skip_run = true;
        self.dialed_at = Some(now);
        self.dial_waiting = true;
        self.down_after_dial = false;
        out.keys.push(KeyAction::Dial(number));
        out.key_notes.push(NOTE_DIAL);
    }
}

/// How long the Mute light waits for the Phone page's answer to a mute key
/// press (C1'). Without one it stays as the page last confirmed (logged).
#[cfg_attr(not(windows), allow(dead_code))]
pub const MUTE_ANSWER: Duration = Duration::from_millis(1000);

/// One headset's buttons, between its reports.
#[derive(Debug)]
pub struct Buttons {
    pub hook: HookTracker,
    /// Amazon's mute as the Phone page last confirmed it during the current
    /// call (window.__VISTA_CALL_MUTED): what the Mute light shows. The
    /// headset's own mute control never changes it; it asks the page (C1').
    pub mute: bool,
    mute_bit: bool,
    busy_bit: bool,
    drop_bit: bool,
    flash_bit: bool,
    busy: BusyHold,
    /// The phone's keypad: dial from the phone, keypad tones.
    dial: DialCollector,
    /// The Phone Keys down in the last report that carried them.
    keys_down: Vec<u16>,
    /// This ring was answered by a press here already: one answer per ring
    /// (G05).
    answered: bool,
    /// The mute this headset asked the page for, and when, until the page
    /// answers (C1').
    mute_asked: Option<(bool, Instant)>,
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
            dial: DialCollector::default(),
            keys_down: Vec::new(),
            answered: false,
            mute_asked: None,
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
        if carries.keys {
            // Each key once, as it goes down (a report shows the keys held).
            // Before the hook: a lift in the same report as the last key
            // belongs to that number.
            let down: Vec<u16> = pressed
                .iter()
                .copied()
                .filter(|&u| phone_key_char(u).is_some())
                .collect();
            for &u in &down {
                if !self.keys_down.contains(&u) {
                    if let Some(c) = phone_key_char(u) {
                        self.dial.key(c, state, now, &mut out);
                    }
                }
            }
            self.keys_down = down;
        }
        if carries.hook {
            let off_hook = has(TEL_HOOK_SWITCH);
            let with_number = self.dial.hook(off_hook, state, now, &mut out);
            if let Some(press) = self.hook.report_press(off_hook, now) {
                if press == Press::Call && !ringing && with_number {
                    // The lift that goes with a number typed on the phone.
                    out.key_notes.push(NOTE_LIFT_WITH_NUMBER);
                } else if press == Press::Call && !ringing && self.dial.after_dial(now) {
                    // Never a press that could end the call the phone just
                    // started. A ring always gets its answer, though.
                    out.key_notes.push(NOTE_CALL_AFTER_DIAL);
                } else {
                    if press == Press::Call && off_hook && self.busy.off_hook(now) {
                        out.hold = None;
                        out.busy_note = Some("line busy came with the handset lifted: answering");
                    }
                    out.presses.push(press);
                }
            }
        }
        // G05: while a call rings, a desk phone's report with Line Busy Tone
        // AND the handset up answers, whatever the hook tracker held. The
        // handset may have been up already (left off the cradle, or up since
        // a number was dialled from the phone): the tracker then sees no lift,
        // and the held Line Busy Tone press would have passed the call on.
        // Answering wins over passing on (a phone that turns a call away
        // doesn't pick up). Once per ring; never with a Drop in the report.
        if ringing
            && self.hook.kind == HookKind::Cradle
            && carries.busy
            && carries.hook
            && has(TEL_LINE_BUSY_TONE)
            && has(TEL_HOOK_SWITCH)
            && !self.answered
            && !out.presses.contains(&Press::Call)
            && !out.presses.contains(&Press::Drop)
        {
            let _ = self.busy.off_hook(now);
            self.busy.clear();
            out.hold = None;
            // Re-learnt from this report: the handset is up.
            self.hook.assume(true);
            out.presses.push(Press::Call);
            out.busy_note = Some("line busy with the handset up while ringing: answering");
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
            // Mute only means something on VISTA's call; between calls it is
            // ignored (every call starts unmuted). C1': the press only ASKS
            // the page; the light waits for Amazon's answer.
            if state.active && bit != self.mute_bit {
                let want = if carries.mute_absolute {
                    // An on/off control: the state it was just set to.
                    Some(bit)
                } else if bit {
                    // A press (not its release): the opposite of what Amazon
                    // last confirmed. Two quick presses ask the same thing,
                    // so a bounce can't undo a mute.
                    Some(!self.mute)
                } else {
                    None
                };
                if let Some(on) = want {
                    self.mute_asked = Some((on, now));
                    out.mute_request = Some(on);
                }
            }
            self.mute_bit = bit;
        }
        // A Line Busy Tone press is never a Reject while a call rings (it is
        // held instead), so only a Drop in the same report stops an answer.
        if ringing && out.presses.contains(&Press::Call) && !out.presses.contains(&Press::Drop) {
            self.hook.call_live(true, now);
            self.answered = true;
            out.answering = true;
        }
        out.wake = self.dial.wake();
        out
    }

    /// The keypad's timers, at `Outcome::wake` (or later): a keypad tone, a
    /// complete number, a lift that never came.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn tick(&mut self, state: CallState, now: Instant) -> Outcome {
        let mut out = Outcome::default();
        self.dial.tick(state, now, &mut out);
        out.wake = self.dial.wake();
        out
    }

    /// Amazon's mute, as the Phone page reported it (window.__VISTA_CALL_MUTED):
    /// SET, never toggled, and only while the call is live; between calls it
    /// is ignored. True when it changed (the Mute light needs writing). Any
    /// report answers a mute this headset asked for, changed or not: the page
    /// answers even when it did nothing (no connected call), so the light
    /// stays honest. A press's echo is no change: no loop.
    pub fn set_mute_from_call(&mut self, muted: bool, state: CallState) -> bool {
        self.mute_asked = None;
        if !state.active {
            return false;
        }
        let before = self.mute;
        self.mute = muted;
        before != muted
    }

    /// MUTE_ANSWER after a mute request (`Outcome::mute_request`) made `at`:
    /// Some(the light's mute, as last confirmed) when the page never answered
    /// it, for the log. The light stays as it was.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn mute_unanswered(&mut self, at: Instant) -> Option<bool> {
        match self.mute_asked {
            Some((_, t)) if t == at => {
                self.mute_asked = None;
                Some(self.mute)
            }
            _ => None,
        }
    }

    /// Whether the caller is on hold, as the Phone page reported it
    /// (window.__VISTA_CALL_HELD): SET, and only while VISTA's call is live.
    /// True when it changed (the lights need writing).
    pub fn set_held_from_call(&mut self, held: bool, state: CallState) -> bool {
        let held = state.active && held;
        let before = self.hook.held;
        self.hook.held = held;
        before != held
    }

    /// The caller is on hold on VISTA's live call (the page's word).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn held(&self) -> bool {
        self.hook.held
    }

    /// A desk phone's Off-Hook light follows its handset right now (the
    /// caller on hold, or the phone's own call being hung up): the shell
    /// rewrites the lights after a report while this holds, or held just
    /// before it.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn off_hook_follows_handset(&self) -> bool {
        self.hook.held || self.hook.dial_hanging_up
    }

    /// The lights for VISTA's `state`, as this device shows them: Ring and
    /// Off-Hook from the call state, Mute as the Phone page confirmed it, Hold
    /// while the caller is on hold on the live call. A desk phone's Off-Hook
    /// is off while its handset is down, or not known to be up yet, and the
    /// caller is on hold (owner 2026-12-03: put down on hold keeps the hold;
    /// the phone must not open its speaker on a held call) or the call the
    /// phone dialled is being hung up (`begin_state`).
    pub fn lights(&self, state: CallState) -> Lights {
        let mut l = lights_for(state, self.mute);
        l.hold = state.active && self.hook.held;
        let dark = l.hold || (state.active && self.hook.dial_hanging_up);
        if dark && self.hook.kind == HookKind::Cradle && self.hook.last != Some(true) {
            l.off_hook = false;
        }
        l
    }

    /// VISTA's call state became `state` (the shell's apply): the call is
    /// ours while it is live; every ring and call starts unmuted and off hold
    /// unless the Phone page last reported otherwise (`mute_at_start`,
    /// `held_at_start`), with nothing held back and nothing collected.
    ///
    /// Some(Press::Hangup) when the new state is the call this desk phone
    /// just dialled and its handset went back down before the call turned
    /// live (C4; within DIAL_CONNECT_WAIT of the dial, still down now): the
    /// shell sends that hang-up at once, and Off-Hook stays off meanwhile so
    /// the phone doesn't open its speaker. Before the call existed there was
    /// nothing to hang up; now it is VISTA's call, the owner's rule holds
    /// ("handset down = always hang up"). The page ends an outbound call that
    /// is still connecting (a plain call).
    pub fn begin_state(
        &mut self,
        state: CallState,
        page_mute: Option<bool>,
        page_held: Option<bool>,
        now: Instant,
    ) -> Option<Press> {
        // Read before new_state forgets it: every new state consumes it.
        let down_after_dial = self.dial.take_down_after_dial(state, now);
        let end_dial = down_after_dial
            && state.active
            && self.hook.kind == HookKind::Cradle
            && self.hook.last == Some(false);
        self.hook.call_live(state.active, now);
        self.new_state();
        self.mute = mute_at_start(state, page_mute);
        self.hook.held = held_at_start(state, page_held);
        self.hook.dial_hanging_up = end_dial;
        end_dial.then_some(Press::Hangup)
    }

    /// The device was just found, with VISTA's call state `state` (the
    /// shell's scan): see `HookTracker::found`. Seen mid-call (a replug, a
    /// wake), it shows the call's mute and hold as the page last reported.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn found(
        &mut self,
        state: CallState,
        page_mute: Option<bool>,
        page_held: Option<bool>,
        now: Instant,
    ) {
        self.hook.found(state.active);
        if state.active {
            self.hook.call_live(true, now);
        }
        self.mute = mute_at_start(state, page_mute);
        self.hook.held = held_at_start(state, page_held);
    }

    /// BUSY_PAIR after a held Line Busy Tone press (`Outcome::hold`): true
    /// when it must go out as a reject now (still held, call still ringing).
    pub fn busy_expired(&mut self, at: Instant, state: CallState) -> bool {
        self.busy.expire(at) && state.ringing && !state.active
    }

    /// VISTA's call state changed: every ring and call starts unmuted and off
    /// hold, a held Line Busy Tone press and an unanswered mute request are
    /// dropped, and so is a number being typed on the phone. (The shell's
    /// `begin_state` then applies the Phone page's last mute and hold.)
    pub fn new_state(&mut self) {
        self.mute = false;
        self.hook.held = false;
        self.hook.dial_hanging_up = false;
        self.busy.clear();
        self.answered = false;
        self.mute_asked = None;
        self.dial.new_state();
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

/// Whether the caller is on hold when VISTA's call state changes to `state`:
/// only on a live call, and only when the Phone page last said so
/// (`page_held`; None from a page that never reports holds). The page says
/// false whenever there is no call.
pub fn held_at_start(state: CallState, page_held: Option<bool>) -> bool {
    state.active && page_held.unwrap_or(false)
}

/// What a press means right now: "call", "reject", "hangup" or "resume", the
/// kinds the page understands. A Drop rejects while ringing and otherwise
/// acts as the call button; a cradle's Hangup is always "hangup"
/// (`press_script` sends it as "call" to a page that doesn't list it) and its
/// Resume always "resume" (nothing at all for a page that doesn't list it).
pub fn press_kind(press: Press, ringing: bool) -> &'static str {
    match press {
        Press::Call => "call",
        Press::Reject => "reject",
        Press::Drop if ringing => "reject",
        Press::Drop => "call",
        Press::Hangup => "hangup",
        Press::Resume => "resume",
    }
}

/// The script the shell runs in the Phone tab for a press. The page's own
/// hook decides when it exists (it knows transfers and holds). Pages from
/// before the hook (the web part not deployed yet) still answer and pass on
/// through the pop-up's live hooks; a hang-up needs the page's hook.
///
/// "hangup" (0.3.7) goes only to a page that lists it in the hook's `kinds`
/// property (`__VISTA_HEADSET_BUTTON.kinds = ['call','reject','hangup',...]`);
/// an older page gets "call", exactly what 0.3.6 sent. "resume" (0.3.7, the
/// handset lifted with the caller on hold) likewise goes only to a page that
/// lists it; any other page gets NOTHING (never "call", which could hang up).
/// The pop-up hooks never see a "hangup" or a "resume": they only ever answer
/// or pass on a ringing call.
pub fn press_script(kind: &str, ringing_contact: Option<&str>) -> String {
    let k = serde_json::Value::String(kind.to_string()).to_string();
    let id = ringing_contact
        .map(|s| serde_json::Value::String(s.to_string()).to_string())
        .unwrap_or_else(|| "null".to_string());
    format!(
        "try{{var w=window,k={k},id={id},f=w.__VISTA_HEADSET_BUTTON;\
if(typeof f==='function'){{\
if(k==='hangup'&&!(Array.isArray(f.kinds)&&f.kinds.indexOf('hangup')>=0)){{k='call'}}\
if(k==='resume'&&!(Array.isArray(f.kinds)&&f.kinds.indexOf('resume')>=0)){{k=''}}\
if(k){{w.__VISTA_HEADSET_BUTTON(k,id)}}}}\
else if(id&&k==='call'&&typeof w.__VISTA_ANSWER_CALL==='function'){{w.__VISTA_ANSWER_CALL(id)}}\
else if(id&&k==='reject'&&typeof w.__VISTA_IGNORE_CALL==='function'){{w.__VISTA_IGNORE_CALL(id)}}\
}}catch(e){{}}"
    )
}

/// The script the shell runs in the Phone tab(s) when the headset's mute
/// control asks for a mute (0.3.7): the page mutes or unmutes Amazon if this
/// desk has a connected call, and answers with Amazon's real mute either way
/// (window.__VISTA_CALL_MUTED), which is what the Mute light then shows (C1').
/// A page without the hook never answers, so the light never claims a mute.
pub fn mute_script(on: bool) -> String {
    format!(
        "try{{var w=window;if(typeof w.__VISTA_HEADSET_MUTE==='function'){{w.__VISTA_HEADSET_MUTE({on})}}}}catch(e){{}}"
    )
}

/// The sentinel the shell's own scripts in the Phone tab open to leave a
/// note in headset.log, followed by a code `headset_note` knows: the only way
/// back from a script the shell runs there (eval returns nothing). Under the
/// Phone-tab recovery's SENTINEL_PREFIX (asserted in lib.rs), accepted only
/// from a Phone tab.
pub const HEADSET_NOTE_SENTINEL: &str = "https://vista-desktop.invalid/__headset_note__/";

/// The headset.log line for a note code the shell's scripts send
/// (HEADSET_NOTE_SENTINEL), or None for anything else (ignored).
pub fn headset_note(code: &str) -> Option<&'static str> {
    match code {
        "no-dial" => Some("Phone page: this page can't dial from the phone (no __VISTA_HEADSET_DIAL): not dialled"),
        "no-tones" => Some("Phone page: this page can't send keypad tones (no __VISTA_HEADSET_DTMF)"),
        _ => None,
    }
}

/// G30: may a tab send a call signal (the shell's call_signal_allowed)?
/// `phone_page`: the tab hosts the Phone page right now; `arming`: the signal
/// arms something (a call going live, a ring, Mute or Hold on); `armed_last`:
/// this tab sent the last accepted arming signal. Returns (allowed, remember
/// this tab as the one that armed). Arming only from the Phone page; clearing
/// also from the tab that armed, wherever its page has gone since (the Phone
/// page's clean-up can run after a client-side navigation already left
/// /voice), and never from any other tab.
pub fn call_signal_rule(phone_page: bool, arming: bool, armed_last: bool) -> (bool, bool) {
    if phone_page {
        (true, arming)
    } else {
        (!arming && armed_last, false)
    }
}

/// True when `digits` is something the phone may hand the page to dial: 1 to
/// MAX_KEYS of '0' to '9', '*' and '#'.
pub fn dialable(digits: &str) -> bool {
    !digits.is_empty()
        && digits.len() <= MAX_KEYS
        && digits
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'*' || b == b'#')
}

/// The script the shell runs in the Phone tab to dial a number typed on the
/// desk phone (C4): window.__VISTA_HEADSET_DIAL(digits). The page decides the
/// rest: a leading 9, 911, whether this desk is free, the caller ID; never
/// queued. A page without the hook leaves the "no-dial" note instead. None
/// for anything that is not `dialable`.
pub fn dial_script(digits: &str) -> Option<String> {
    if !dialable(digits) {
        return None;
    }
    let d = serde_json::Value::String(digits.to_string()).to_string();
    Some(format!(
        "try{{var w=window;if(typeof w.__VISTA_HEADSET_DIAL==='function'){{w.__VISTA_HEADSET_DIAL({d})}}else{{w.open('{note}no-dial')}}}}catch(e){{}}",
        d = d,
        note = HEADSET_NOTE_SENTINEL
    ))
}

/// The script the shell runs in the Phone tab for one key pressed on the
/// desk phone during VISTA's call (C5): window.__VISTA_HEADSET_DTMF(key); the
/// page sends it as a keypad tone on a connected call and ignores it
/// otherwise. A page without the hook leaves the "no-tones" note. None for
/// anything but '0' to '9', '*' and '#'.
pub fn dtmf_script(key: char) -> Option<String> {
    if !(key.is_ascii_digit() || key == '*' || key == '#') {
        return None;
    }
    Some(format!(
        "try{{var w=window;if(typeof w.__VISTA_HEADSET_DTMF==='function'){{w.__VISTA_HEADSET_DTMF(\"{k}\")}}else{{w.open('{note}no-tones')}}}}catch(e){{}}",
        k = key,
        note = HEADSET_NOTE_SENTINEL
    ))
}

// headset.log lines for the shell's keypad work (lib.rs). Fixed texts: never
// a digit, never a count of digits (G10).
pub const LOG_DIAL_SENT: &str = "phone keypad: number handed to the Phone page";
pub const LOG_DIAL_BUSY: &str = "phone keypad: a call rings or is live here: not dialled";
pub const LOG_DIAL_NO_TAB: &str = "phone keypad: no Phone tab open: not dialled";
pub const LOG_DIAL_NOT_A_NUMBER: &str = "phone keypad: not a phone number: not dialled";
pub const LOG_TONE_SENT: &str = "phone keypad: a key handed to the Phone page as a tone";
pub const LOG_TONE_NO_CALL: &str = "phone keypad: a key with no call here: no tone";

/// One pressed usage as headset.log shows it: "page:usage" in hex, except a
/// phone keypad key (Telephony 0xB0 to 0xBF), which is only ever "key". A
/// number typed on the phone never reaches the log, not even key by key
/// (G10: the 12-03 log held a typed number twice).
pub fn usage_for_log(page: u16, usage: u16) -> String {
    if page == TELEPHONY_PAGE && (TEL_PHONE_KEY_0..=TEL_PHONE_KEY_LAST).contains(&usage) {
        "key".to_string()
    } else {
        format!("{page:02x}:{usage:02x}")
    }
}

/// A report's pressed usages (page, usage) for headset.log (`usage_for_log`).
pub fn usages_for_log(list: &[(u16, u16)]) -> String {
    list.iter()
        .map(|&(page, usage)| usage_for_log(page, usage))
        .collect::<Vec<_>>()
        .join(" ")
}

// ─── Tests (the pure parts; the Win32 I/O needs a real headset) ─────

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn an_ignored_ring_never_shows_as_a_live_call() {
        // Ringing: the ring light, never Off-Hook (CALL_ACTIVE is already up).
        let ring = CallState::shown(true, true, false);
        assert_eq!(ring, CallState { ringing: true, active: false });
        assert!(lights_for(ring, false).ring && !lights_for(ring, false).off_hook);
        // Ignore on the pop-up: the ring is gone, CALL_ACTIVE is still the
        // ignored ring's until the page says otherwise → nothing lit.
        let ignored = CallState::shown(false, true, true);
        assert_eq!(ignored, CallState { ringing: false, active: false });
        let lights = lights_for(ignored, false);
        assert!(!lights.ring && !lights.off_hook, "{lights:?}");
        // The page's next signal clears the hold: a call it says is live shows.
        assert_eq!(CallState::shown(false, true, false), CallState { ringing: false, active: true });
        assert_eq!(CallState::shown(false, false, false), CallState::default());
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
                mute: false,
                hold: false
            }
        );
        assert_eq!(
            lights_for(live, true),
            Lights {
                ring: false,
                off_hook: true,
                mute: true,
                hold: false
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
                mute: false,
                hold: false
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
            keys: true,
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
        // Six mute presses: on, off, on, off, on, off (the owner watched the
        // light). Since C1' each press only asks the page; the light follows
        // the page's answer (Amazon muted / unmuted).
        for (i, ms) in [6238u64, 7419, 12761, 15168, 18258, 20533].iter().enumerate() {
            let want = i % 2 == 0;
            let press = b.report(mp45(), &[HOOK, MUTE], LIVE, at(t0, *ms));
            assert_eq!(press.mute_request, Some(want), "press {i}");
            assert!(press.presses.is_empty(), "mute is never a call press");
            assert_eq!(b.mute, !want, "press {i}: the light waits for the page");
            assert!(b.set_mute_from_call(want, LIVE), "press {i}: the page's answer");
            assert_eq!(b.lights(LIVE).mute, want, "press {i}");
            let release = b.report(mp45(), &[HOOK], LIVE, at(t0, ms + 1));
            assert_eq!(release.mute_request, None, "the release asks nothing");
        }
        // Digits during the call, one per press at human pace: each one a
        // keypad tone, BURST_GAP later (C5). Never a press.
        for (ms, key, tone) in [(22310u64, 0xB2u16, '2'), (22930, 0xB4, '4'), (24269, 0xB9, '9')] {
            let digit = b.report(mp45(), &[HOOK, key], LIVE, at(t0, ms));
            assert!(digit.presses.is_empty());
            assert!(digit.keys.is_empty(), "held back BURST_GAP");
            assert_eq!(digit.wake, Some(at(t0, ms + 50)));
            let up = b.report(mp45(), &[HOOK], LIVE, at(t0, ms + 1));
            assert!(up.keys.is_empty() && up.presses.is_empty());
            let due = b.tick(LIVE, at(t0, ms + 50));
            assert_eq!(due.keys, vec![KeyAction::Dtmf(tone)]);
            assert_eq!(due.wake, None);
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
    fn g05_line_busy_with_the_handset_already_up_answers() {
        // The handset was left off the cradle, or has been up since a number
        // was dialled from the phone (headset.log 12-03: hook up and held for
        // 50 minutes). A call rings and the phone reports Line Busy Tone with
        // the hook bit still set: the tracker sees no lift. Until 0.3.7 the
        // held Line Busy Tone then passed the call on (G05). Now it answers.
        let t0 = Instant::now();
        let mut b = Buttons::with_hook(HookKind::Cradle);
        b.hook.assume(true);
        let out = b.report(mp45(), &[HOOK, LINE_BUSY], RING, at(t0, 0));
        assert_eq!(out.presses, vec![Press::Call], "{out:?}");
        assert!(out.answering);
        assert_eq!(out.hold, None, "nothing held to reject");
        assert!(out.busy_note.is_some());
        assert!(!b.busy_expired(at(t0, 0), RING), "never a reject");
        // The same report again is no second answer.
        let again = b.report(mp45(), &[HOOK, LINE_BUSY], RING, at(t0, 30));
        assert!(again.presses.is_empty(), "{again:?}");
        let alone = b.report(mp45(), &[HOOK], RING, at(t0, 900));
        assert!(alone.presses.is_empty(), "line busy letting go: nothing");
        // VISTA's call goes live (the shell's apply), the handset goes down:
        // the hang-up.
        b.hook.sent(true);
        b.begin_state(LIVE, None, None, at(t0, 1000));
        let down = b.report(mp45(), &[], LIVE, at(t0, 9000));
        assert_eq!(down.presses, vec![Press::Hangup]);
    }

    #[test]
    fn g05_the_handset_already_up_and_a_repeat_report_first_still_answers() {
        // The handset up since a phone dial; the ring's first report repeats
        // the hook alone (nothing changed), then Line Busy Tone comes with it.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        let first = b.report(mp45(), &[HOOK], RING, at(t0, 0));
        assert_eq!(first, Outcome::default(), "the handset was already up: no press");
        let answer = b.report(mp45(), &[HOOK, LINE_BUSY], RING, at(t0, 4000));
        assert_eq!(answer.presses, vec![Press::Call]);
        assert!(answer.answering);
        assert!(!b.busy_expired(at(t0, 4000), RING));
    }

    #[test]
    fn g05_the_ring_dropping_the_hook_bit_then_a_lift_answers_once() {
        // The ring's output report may make the phone drop its hook-up bit:
        // then the lift is a normal lift (line busy, then line busy + hook).
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        let dropped = b.report(mp45(), &[], RING, at(t0, 0));
        assert!(dropped.presses.is_empty(), "down while ringing never declines");
        let busy = b.report(mp45(), &[LINE_BUSY], RING, at(t0, 2000));
        assert!(busy.presses.is_empty());
        let lift = b.report(mp45(), &[LINE_BUSY, HOOK], RING, at(t0, 2002));
        assert_eq!(lift.presses, vec![Press::Call], "one answer");
        assert!(lift.answering);
        assert!(!b.busy_expired(busy.hold.expect("held"), RING), "no reject");
    }

    #[test]
    fn g05_is_for_desk_phones_only_and_never_beats_a_drop() {
        // A headset keeps the 0.3.6 reading: Line Busy Tone held back.
        let t0 = Instant::now();
        let mut b = Buttons::with_hook(HookKind::Toggle);
        b.hook.assume(true);
        let carries = Carries {
            hook: true,
            busy: true,
            ..Default::default()
        };
        let out = b.report(carries, &[HOOK, LINE_BUSY], RING, at(t0, 0));
        assert!(out.presses.is_empty(), "{out:?}");
        assert!(out.hold.is_some());
        // A desk phone with a Drop in the same report: the drop wins.
        let mut d = Buttons::with_hook(HookKind::Cradle);
        d.hook.assume(true);
        let carries = Carries {
            drop: true,
            ..mp45()
        };
        let out = d.report(carries, &[HOOK, LINE_BUSY, TEL_DROP], RING, at(t0, 0));
        assert_eq!(out.presses, vec![Press::Drop]);
        assert!(!out.answering);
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

    // ── Dial from the phone (C4) and keypad tones (C5), 0.3.7 ──

    /// A made-up test number (555-01xx is reserved for fiction), as Phone
    /// Key usages.
    const TEST_NUMBER: &str = "2025550123";

    fn usages_of(number: &str) -> Vec<u16> {
        number
            .chars()
            .map(|c| match c {
                '*' => TEL_PHONE_KEY_STAR,
                '#' => TEL_PHONE_KEY_POUND,
                d => TEL_PHONE_KEY_0 + d.to_digit(10).expect("a digit") as u16,
            })
            .collect()
    }

    /// Sends `number` the way the MP45 sends a stored number (12-03): each
    /// key down then up, `step_ms` apart, `extra` usages held in every report
    /// (the hook bit when the handset is up). Returns the time of the last
    /// report and everything the reports produced.
    fn send_keys(
        b: &mut Buttons,
        number: &str,
        extra: &[u16],
        state: CallState,
        t0: Instant,
        start_ms: u64,
        step_ms: u64,
    ) -> (u64, Vec<Outcome>) {
        let mut outs = Vec::new();
        let mut ms = start_ms;
        for u in usages_of(number) {
            let mut down = extra.to_vec();
            down.push(u);
            outs.push(b.report(mp45(), &down, state, at(t0, ms)));
            outs.push(b.report(mp45(), extra, state, at(t0, ms)));
            ms += step_ms;
        }
        (ms - step_ms, outs)
    }

    fn all_presses(outs: &[Outcome]) -> Vec<Press> {
        outs.iter().flat_map(|o| o.presses.iter().copied()).collect()
    }

    fn all_keys(outs: &[Outcome]) -> Vec<KeyAction> {
        outs.iter().flat_map(|o| o.keys.iter().cloned()).collect()
    }

    fn dial(number: &str) -> KeyAction {
        KeyAction::Dial(number.to_string())
    }

    #[test]
    fn phone_keys_are_digits_star_and_pound() {
        for (i, c) in "0123456789".chars().enumerate() {
            assert_eq!(phone_key_char(TEL_PHONE_KEY_0 + i as u16), Some(c));
        }
        assert_eq!(phone_key_char(TEL_PHONE_KEY_STAR), Some('*'));
        assert_eq!(phone_key_char(TEL_PHONE_KEY_POUND), Some('#'));
        for other in [0xBCu16, 0xBD, 0xBE, 0xBF, HOOK, MUTE, LINE_BUSY, 0xAF, 0xC0] {
            assert_eq!(phone_key_char(other), None, "{other:#x}");
        }
        assert_eq!(usages_of("0*#9"), vec![0xB0, 0xBA, 0xBB, 0xB9]);
    }

    #[test]
    fn mp45_typed_then_lifted_dials_and_the_lift_is_no_call_press() {
        // headset.log 12-03 +1566.080..094: ten keys about 1.4 ms apart with
        // the hook bit clear, then [0b:20] 1 ms after the last key. 0.3.6 sent
        // that lift as 'press Call' and dialled nothing.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let (last, outs) = send_keys(&mut b, TEST_NUMBER, &[], IDLE, t0, 0, 1);
        assert!(all_presses(&outs).is_empty());
        assert!(all_keys(&outs).is_empty(), "nothing dials mid-burst");
        assert_eq!(outs.last().and_then(|o| o.wake), Some(at(t0, last + 150)));
        let lift = b.report(mp45(), &[HOOK], IDLE, at(t0, last + 1));
        assert!(lift.presses.is_empty(), "the lift goes with the number: {lift:?}");
        assert_eq!(lift.key_notes, vec![NOTE_LIFT_WITH_NUMBER]);
        assert!(!lift.answering);
        assert!(b.tick(IDLE, at(t0, last + 149)).keys.is_empty(), "not before BURST_END");
        let end = b.tick(IDLE, at(t0, last + 150));
        assert_eq!(end.keys, vec![dial(TEST_NUMBER)], "the whole number, once");
        assert_eq!(end.key_notes, vec![NOTE_DIAL]);
        assert_eq!(end.wake, None, "nothing left to time");
        assert!(b.tick(IDLE, at(t0, last + 400)).keys.is_empty(), "never twice");
    }

    #[test]
    fn mp45_repeat_burst_with_the_handset_up_dials_again() {
        // headset.log 12-03 +1594.863..881: the same ten keys again, the hook
        // bit held in every report and no hook change. With VISTA idle (the
        // first dial failed or ended), that is the phone's redial.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        let _ = b.report(mp45(), &[HOOK], IDLE, at(t0, 0));
        let (last, outs) = send_keys(&mut b, TEST_NUMBER, &[HOOK], IDLE, t0, 28_800, 2);
        assert!(all_presses(&outs).is_empty(), "the hook never changed");
        let end = b.tick(IDLE, at(t0, last + 150));
        assert_eq!(end.keys, vec![dial(TEST_NUMBER)]);
    }

    #[test]
    fn a_burst_while_a_call_is_live_or_connecting_dials_nothing_and_sends_no_tones() {
        // The repeat burst while the first dial's call is still connecting or
        // live (VISTA's state active either way): ignored, never queued.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        b.begin_state(LIVE, None, None, at(t0, 0));
        b.hook.sent(true);
        let (last, outs) = send_keys(&mut b, TEST_NUMBER, &[HOOK], LIVE, t0, 1000, 1);
        assert!(all_presses(&outs).is_empty());
        assert!(all_keys(&outs).is_empty());
        let notes: Vec<&str> = outs.iter().flat_map(|o| o.key_notes.iter().copied()).collect();
        assert_eq!(notes, vec![NOTE_LIVE_BURST], "noted once");
        for ms in [last + 50, last + 150, last + 5000] {
            let t = b.tick(LIVE, at(t0, ms));
            assert!(t.keys.is_empty(), "{ms}: {t:?}");
        }
        // The call ends; nothing was kept for later.
        b.begin_state(IDLE, None, None, at(t0, 9000));
        assert!(b.tick(IDLE, at(t0, 9200)).keys.is_empty());
    }

    #[test]
    fn a_burst_while_a_call_rings_is_nothing_and_lifting_still_answers() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.begin_state(RING, None, None, at(t0, 0));
        let (last, outs) = send_keys(&mut b, TEST_NUMBER, &[], RING, t0, 100, 1);
        assert!(all_presses(&outs).is_empty());
        assert!(all_keys(&outs).is_empty());
        assert!(b.tick(RING, at(t0, last + 150)).keys.is_empty());
        // Lift to answer always wins: line busy, then line busy + hook.
        let _ = b.report(mp45(), &[LINE_BUSY], RING, at(t0, last + 200));
        let lift = b.report(mp45(), &[LINE_BUSY, HOOK], RING, at(t0, last + 202));
        assert_eq!(lift.presses, vec![Press::Call]);
        assert!(lift.answering);
        assert!(lift.keys.is_empty() && lift.key_notes.is_empty());
    }

    #[test]
    fn a_ring_arriving_while_a_number_is_typed_drops_the_number() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let (last, _) = send_keys(&mut b, TEST_NUMBER, &[], IDLE, t0, 0, 1);
        b.begin_state(RING, None, None, at(t0, last + 50));
        // The handset lifted on the ring answers it (never dials).
        let _ = b.report(mp45(), &[LINE_BUSY], RING, at(t0, last + 60));
        let lift = b.report(mp45(), &[LINE_BUSY, HOOK], RING, at(t0, last + 61));
        assert_eq!(lift.presses, vec![Press::Call]);
        assert!(b.tick(RING, at(t0, last + 150)).keys.is_empty());
        b.begin_state(IDLE, None, None, at(t0, last + 5000));
        assert!(b.tick(IDLE, at(t0, last + 5150)).keys.is_empty(), "never queued");
    }

    #[test]
    fn typed_with_the_handset_down_then_lifted_within_two_seconds_dials() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let (last, _) = send_keys(&mut b, TEST_NUMBER, &[], IDLE, t0, 0, 1);
        let end = b.tick(IDLE, at(t0, last + 150));
        assert!(end.keys.is_empty(), "the handset is down: wait for it");
        assert_eq!(end.wake, Some(at(t0, last + 150 + 2000 + 1)));
        let lift = b.report(mp45(), &[HOOK], IDLE, at(t0, last + 150 + 2000));
        assert_eq!(lift.keys, vec![dial(TEST_NUMBER)], "lifted within LIFT_WAIT");
        assert!(lift.presses.is_empty(), "the lift dialled: no call press");
        assert_eq!(lift.key_notes, vec![NOTE_DIAL, NOTE_LIFT_WITH_NUMBER]);
    }

    #[test]
    fn typed_with_the_handset_down_and_never_lifted_is_dropped() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let (last, _) = send_keys(&mut b, TEST_NUMBER, &[], IDLE, t0, 0, 1);
        let _ = b.tick(IDLE, at(t0, last + 150));
        let late = b.tick(IDLE, at(t0, last + 150 + 2001));
        assert!(late.keys.is_empty());
        assert_eq!(late.key_notes, vec![NOTE_NOT_LIFTED]);
        assert_eq!(late.wake, None);
        // A later lift is a plain call press again (the page does nothing
        // with it while idle), and dials nothing.
        let lift = b.report(mp45(), &[HOOK], IDLE, at(t0, last + 6000));
        assert_eq!(lift.presses, vec![Press::Call]);
        assert!(lift.keys.is_empty());
    }

    #[test]
    fn a_lift_after_the_wait_but_before_its_timer_is_too_late() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let (last, _) = send_keys(&mut b, TEST_NUMBER, &[], IDLE, t0, 0, 1);
        let _ = b.tick(IDLE, at(t0, last + 150));
        let lift = b.report(mp45(), &[HOOK], IDLE, at(t0, last + 150 + 2001));
        assert!(lift.keys.is_empty(), "past LIFT_WAIT");
        assert_eq!(lift.presses, vec![Press::Call]);
        assert_eq!(lift.key_notes, vec![NOTE_NOT_LIFTED]);
    }

    #[test]
    fn lifted_first_then_typed_slowly_dials_after_four_seconds_of_quiet() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let lift = b.report(mp45(), &[HOOK], IDLE, at(t0, 0));
        assert_eq!(lift.presses, vec![Press::Call], "no number yet: a plain lift");
        let (last, outs) = send_keys(&mut b, TEST_NUMBER, &[HOOK], IDLE, t0, 1000, 700);
        assert!(all_presses(&outs).is_empty() && all_keys(&outs).is_empty());
        assert_eq!(outs.last().and_then(|o| o.wake), Some(at(t0, last + 4000)));
        assert!(b.tick(IDLE, at(t0, last + 150)).keys.is_empty(), "slow typing goes on");
        assert!(b.tick(IDLE, at(t0, last + 3999)).keys.is_empty());
        let quiet = b.tick(IDLE, at(t0, last + 4000));
        assert_eq!(quiet.keys, vec![dial(TEST_NUMBER)]);
    }

    #[test]
    fn pound_ends_a_slowly_typed_number_at_once_and_is_not_dialled() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let _ = b.report(mp45(), &[HOOK], IDLE, at(t0, 0));
        let (last, _) = send_keys(&mut b, TEST_NUMBER, &[HOOK], IDLE, t0, 1000, 600);
        let (_, outs) = send_keys(&mut b, "#", &[HOOK], IDLE, t0, last + 800, 1);
        assert_eq!(all_keys(&outs), vec![dial(TEST_NUMBER)], "no '#' in the number");
        assert!(b.tick(IDLE, at(t0, last + 5000)).keys.is_empty(), "only once");
        // '#' with nothing typed dials nothing.
        let (_, outs) = send_keys(&mut b, "#", &[HOOK], IDLE, t0, last + 9000, 1);
        assert!(all_keys(&outs).is_empty());
    }

    #[test]
    fn typed_slowly_with_the_handset_up_then_put_down_is_dropped() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let _ = b.report(mp45(), &[HOOK], IDLE, at(t0, 0));
        let (last, _) = send_keys(&mut b, "202555", &[HOOK], IDLE, t0, 1000, 500);
        let down = b.report(mp45(), &[], IDLE, at(t0, last + 1000));
        assert_eq!(down.key_notes, vec![NOTE_PUT_DOWN]);
        assert!(down.presses.is_empty(), "down with no call is no press");
        assert_eq!(down.wake, None);
        assert!(b.tick(IDLE, at(t0, last + 9000)).keys.is_empty());
    }

    #[test]
    fn a_burst_replaces_keys_typed_before_it() {
        // Lifted, one key typed by hand, then the phone's Call key sends its
        // stored number as a burst: the burst alone is the number.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let _ = b.report(mp45(), &[HOOK], IDLE, at(t0, 0));
        let _ = send_keys(&mut b, "1", &[HOOK], IDLE, t0, 500, 1);
        let (last, _) = send_keys(&mut b, TEST_NUMBER, &[HOOK], IDLE, t0, 1500, 1);
        let end = b.tick(IDLE, at(t0, last + 150));
        assert_eq!(end.keys, vec![dial(TEST_NUMBER)]);
    }

    #[test]
    fn keys_typed_one_by_one_with_the_handset_down_dial_on_a_quick_lift() {
        // If the phone sends keys live with the handset down: the number is
        // complete once the handset is lifted (BURST_END after the last key).
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let (last, _) = send_keys(&mut b, TEST_NUMBER, &[], IDLE, t0, 0, 600);
        let lift = b.report(mp45(), &[HOOK], IDLE, at(t0, last + 100));
        assert!(lift.presses.is_empty() && lift.keys.is_empty());
        assert_eq!(lift.wake, Some(at(t0, last + 150)), "complete at BURST_END, not after SLOW_QUIET");
        let end = b.tick(IDLE, at(t0, last + 150));
        assert_eq!(end.keys, vec![dial(TEST_NUMBER)]);
    }

    #[test]
    fn too_many_keys_are_never_dialled() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let long: String = std::iter::repeat("0123456789").take(3).collect();
        let (last, _) = send_keys(&mut b, &long, &[], IDLE, t0, 0, 1);
        let _ = b.report(mp45(), &[HOOK], IDLE, at(t0, last + 1));
        let end = b.tick(IDLE, at(t0, last + 150));
        assert!(end.keys.is_empty());
        assert_eq!(end.key_notes, vec![NOTE_TOO_LONG]);
    }

    #[test]
    fn call_presses_are_ignored_for_three_seconds_after_a_phone_dial_but_a_ring_still_answers() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let (last, _) = send_keys(&mut b, TEST_NUMBER, &[], IDLE, t0, 0, 1);
        let _ = b.report(mp45(), &[HOOK], IDLE, at(t0, last + 1));
        let dialled = b.tick(IDLE, at(t0, last + 150));
        assert_eq!(dialled.keys.len(), 1);
        let d = last + 150;
        // The handset bounces before VISTA's state turns active.
        let down = b.report(mp45(), &[], IDLE, at(t0, d + 100));
        assert!(down.presses.is_empty(), "down with no call of ours: no press");
        let up = b.report(mp45(), &[HOOK], IDLE, at(t0, d + 200));
        assert!(up.presses.is_empty(), "a call press right after a dial");
        assert_eq!(up.key_notes, vec![NOTE_CALL_AFTER_DIAL]);
        // The call connects (VISTA active): a toggle-like call press inside
        // the window is still ignored. (The cradle's own hang-up is not a
        // call press: it always goes out.)
        b.begin_state(LIVE, None, None, at(t0, d + 600));
        b.hook.sent(true);
        let hang = b.report(mp45(), &[], LIVE, at(t0, d + 1000));
        assert_eq!(hang.presses, vec![Press::Hangup], "putting it down hangs up");
        // Idle again inside the window; a lift is ignored...
        b.begin_state(IDLE, None, None, at(t0, d + 1500));
        b.hook.sent(false);
        let lift = b.report(mp45(), &[HOOK], IDLE, at(t0, d + 2000));
        assert!(lift.presses.is_empty());
        let _ = b.report(mp45(), &[], IDLE, at(t0, d + 2500));
        // ...but a ring inside the window is answered by lifting.
        b.begin_state(RING, None, None, at(t0, d + 2600));
        let _ = b.report(mp45(), &[LINE_BUSY], RING, at(t0, d + 2700));
        let answer = b.report(mp45(), &[LINE_BUSY, HOOK], RING, at(t0, d + 2702));
        assert_eq!(answer.presses, vec![Press::Call], "lift to answer always wins");
        assert!(answer.answering);
        // And once the window is over, an idle lift is a call press again.
        let mut c = mp45_buttons();
        let (last, _) = send_keys(&mut c, TEST_NUMBER, &[], IDLE, t0, 0, 1);
        let _ = c.report(mp45(), &[HOOK], IDLE, at(t0, last + 1));
        let _ = c.tick(IDLE, at(t0, last + 150));
        let _ = c.report(mp45(), &[], IDLE, at(t0, last + 1000));
        let later = c.report(mp45(), &[HOOK], IDLE, at(t0, last + 150 + 3000));
        assert_eq!(later.presses, vec![Press::Call]);
    }

    /// A fresh MP45 dials TEST_NUMBER from its keypad (typed with the handset
    /// down, then lifted): the time of the dial, the handset up.
    fn dialled_from_the_phone(b: &mut Buttons, t0: Instant) -> u64 {
        let (last, _) = send_keys(b, TEST_NUMBER, &[], IDLE, t0, 0, 1);
        let _ = b.report(mp45(), &[HOOK], IDLE, at(t0, last + 1));
        assert_eq!(b.tick(IDLE, at(t0, last + 150)).keys, vec![dial(TEST_NUMBER)]);
        last + 150
    }

    #[test]
    fn a_handset_put_down_before_the_phones_call_turns_live_hangs_it_up_when_it_does() {
        // Lifted (the phone dials), then put straight back down while VISTA
        // is still idle: Streams has not shown the new call yet, so there is
        // nothing to hang up. In real life the number may be 911 typed by
        // mistake. When the call turns live it is hung up at once, exactly
        // once, and Off-Hook stays off so the phone never opens its speaker.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let d = dialled_from_the_phone(&mut b, t0);
        let down = b.report(mp45(), &[], IDLE, at(t0, d + 300));
        assert!(down.presses.is_empty(), "no call of ours yet: {down:?}");
        assert_eq!(down.key_notes, vec![NOTE_DOWN_AFTER_DIAL]);
        // onConnecting, then STATE_SETTLE: VISTA's call is live.
        assert_eq!(
            b.begin_state(LIVE, None, None, at(t0, d + 1500)),
            Some(Press::Hangup)
        );
        assert_eq!(press_kind(Press::Hangup, false), "hangup");
        assert!(b.off_hook_follows_handset());
        let l = b.lights(LIVE);
        assert!(!l.off_hook && !l.ring, "handset down: Off-Hook stays off");
        b.hook.sent(l.off_hook);
        // The handset staying down adds nothing.
        let still = b.report(mp45(), &[], LIVE, at(t0, d + 1600));
        assert!(still.presses.is_empty(), "{still:?}");
        // The page ends the call: idle, all dark, nothing left over.
        assert_eq!(b.begin_state(IDLE, None, None, at(t0, d + 2000)), None);
        assert_eq!(b.lights(IDLE), Lights::default());
        assert!(!b.off_hook_follows_handset());
        assert_eq!(b.begin_state(LIVE, None, None, at(t0, d + 2500)), None, "only once");
        assert!(b.lights(LIVE).off_hook);
    }

    #[test]
    fn a_put_down_after_a_phone_dial_is_undone_by_a_lift_and_forgotten_by_any_new_state() {
        let t0 = Instant::now();

        // A bounce (down, up) before the call turns live: nothing.
        let mut b = mp45_buttons();
        let d = dialled_from_the_phone(&mut b, t0);
        let _ = b.report(mp45(), &[], IDLE, at(t0, d + 100));
        let _ = b.report(mp45(), &[HOOK], IDLE, at(t0, d + 200));
        assert_eq!(b.begin_state(LIVE, None, None, at(t0, d + 900)), None);
        assert!(b.lights(LIVE).off_hook, "the handset is up: an ordinary call");

        // Down when the call turned live, then lifted again before the page
        // ended it: the lift is catching up (no press, even past AFTER_DIAL),
        // Off-Hook comes back, and the next put-down is an ordinary hang-up.
        let mut b = mp45_buttons();
        let d = dialled_from_the_phone(&mut b, t0);
        let _ = b.report(mp45(), &[], IDLE, at(t0, d + 300));
        assert_eq!(
            b.begin_state(LIVE, None, None, at(t0, d + 1200)),
            Some(Press::Hangup)
        );
        let off_hook = b.lights(LIVE).off_hook;
        assert!(!off_hook);
        b.hook.sent(off_hook);
        let lift = b.report(mp45(), &[HOOK], LIVE, at(t0, d + 5000));
        assert!(lift.presses.is_empty(), "{lift:?}");
        assert!(!b.off_hook_follows_handset());
        assert!(b.lights(LIVE).off_hook, "handset up: Off-Hook back on");
        b.hook.sent(true);
        let end = b.report(mp45(), &[], LIVE, at(t0, d + 9000));
        assert_eq!(end.presses, vec![Press::Hangup]);

        // A ring in between forgets the put-down: a call answered on screen
        // afterwards is never hung up by it.
        let mut b = mp45_buttons();
        let d = dialled_from_the_phone(&mut b, t0);
        let _ = b.report(mp45(), &[], IDLE, at(t0, d + 300));
        assert_eq!(b.begin_state(RING, None, None, at(t0, d + 800)), None);
        assert_eq!(b.begin_state(LIVE, None, None, at(t0, d + 1500)), None);
        assert!(b.lights(LIVE).off_hook);

        // A call that turns live only after DIAL_CONNECT_WAIT is not taken
        // for the phone's dial.
        let mut b = mp45_buttons();
        let d = dialled_from_the_phone(&mut b, t0);
        let _ = b.report(mp45(), &[], IDLE, at(t0, d + 300));
        assert_eq!(b.begin_state(LIVE, None, None, at(t0, d + 10_000)), None);
        assert!(b.lights(LIVE).off_hook);

        // A put-down after DIAL_CONNECT_WAIT is nothing to remember.
        let mut b = mp45_buttons();
        let d = dialled_from_the_phone(&mut b, t0);
        let late = b.report(mp45(), &[], IDLE, at(t0, d + 10_500));
        assert!(late.presses.is_empty() && late.key_notes.is_empty(), "{late:?}");
        assert_eq!(b.begin_state(LIVE, None, None, at(t0, d + 11_000)), None);

        // The dial became VISTA's call (handset up) and that call is over
        // already; the handset put down afterwards is not about it: a call
        // placed on screen right after is never hung up by it.
        let mut b = mp45_buttons();
        let d = dialled_from_the_phone(&mut b, t0);
        assert_eq!(b.begin_state(LIVE, None, None, at(t0, d + 800)), None);
        b.hook.sent(true);
        assert_eq!(b.begin_state(IDLE, None, None, at(t0, d + 2000)), None);
        b.hook.sent(false);
        let down = b.report(mp45(), &[], IDLE, at(t0, d + 2500));
        assert!(down.presses.is_empty() && down.key_notes.is_empty(), "{down:?}");
        assert_eq!(b.begin_state(LIVE, None, None, at(t0, d + 4000)), None);
        assert!(b.lights(LIVE).off_hook);
    }

    #[test]
    fn a_number_again_right_after_a_phone_dial_is_never_a_second_call() {
        // Lifted, typed slowly, dialled after SLOW_QUIET; then the MP45's
        // Call key re-sends the number as a burst before VISTA's call shows.
        // Nothing yet says a call is under way, so only the collector can
        // stop a second agent.connect.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let _ = b.report(mp45(), &[HOOK], IDLE, at(t0, 0));
        let (last, _) = send_keys(&mut b, TEST_NUMBER, &[HOOK], IDLE, t0, 1000, 700);
        let quiet = b.tick(IDLE, at(t0, last + 4000));
        assert_eq!(quiet.keys, vec![dial(TEST_NUMBER)]);
        let d = last + 4000;
        let (again, outs) = send_keys(&mut b, TEST_NUMBER, &[HOOK], IDLE, t0, d + 500, 1);
        assert!(all_keys(&outs).is_empty() && all_presses(&outs).is_empty());
        let end = b.tick(IDLE, at(t0, again + 150));
        assert!(end.keys.is_empty(), "never a second call: {end:?}");
        assert_eq!(end.key_notes, vec![NOTE_DIAL_AGAIN]);
        assert_eq!(end.wake, None, "nothing kept for later");
        assert!(b.tick(IDLE, at(t0, again + 2000)).keys.is_empty(), "never queued");
        // Once AFTER_DIAL is over (the first call failed or ended), the
        // phone's redial dials again.
        let (redial, _) = send_keys(&mut b, TEST_NUMBER, &[HOOK], IDLE, t0, d + 3000, 1);
        assert_eq!(
            b.tick(IDLE, at(t0, redial + 150)).keys,
            vec![dial(TEST_NUMBER)]
        );

        // '#' ends a slow number, then the Call key: the same.
        let mut c = mp45_buttons();
        let _ = c.report(mp45(), &[HOOK], IDLE, at(t0, 0));
        let (last, _) = send_keys(&mut c, TEST_NUMBER, &[HOOK], IDLE, t0, 1000, 600);
        let (pound, outs) = send_keys(&mut c, "#", &[HOOK], IDLE, t0, last + 800, 1);
        assert_eq!(all_keys(&outs), vec![dial(TEST_NUMBER)]);
        let (again, _) = send_keys(&mut c, TEST_NUMBER, &[HOOK], IDLE, t0, pound + 400, 1);
        let end = c.tick(IDLE, at(t0, again + 150));
        assert!(end.keys.is_empty(), "{end:?}");
        assert_eq!(end.key_notes, vec![NOTE_DIAL_AGAIN]);
    }

    #[test]
    fn the_first_report_after_the_phone_is_found_only_teaches_where_the_handset_is() {
        let t0 = Instant::now();
        // Found while VISTA is idle with its handset off the cradle: the
        // phone reports on change only, so its first report is the first key
        // typed, hook bit set. No lift: the number goes on as typed with the
        // handset up and dials once, after SLOW_QUIET, never one key alone.
        // (The scan assumes on-hook; also with the tracker knowing better.)
        for tracker_knows_up in [false, true] {
            let mut b = mp45_buttons();
            if tracker_knows_up {
                b.hook.assume(true);
            }
            let mut outs = Vec::new();
            let mut ms = 0;
            for c in TEST_NUMBER.chars() {
                let (_, o) = send_keys(&mut b, &c.to_string(), &[HOOK], IDLE, t0, ms, 1);
                outs.extend(o);
                // The keypad timer runs as it would in the app.
                outs.push(b.tick(IDLE, at(t0, ms + 150)));
                ms += 700;
            }
            let last = ms - 700;
            assert!(all_keys(&outs).is_empty(), "{tracker_knows_up}: {outs:?}");
            assert!(all_presses(&outs).is_empty(), "{tracker_knows_up}: no call press");
            assert!(b.tick(IDLE, at(t0, last + 3999)).keys.is_empty());
            assert_eq!(
                b.tick(IDLE, at(t0, last + 4000)).keys,
                vec![dial(TEST_NUMBER)]
            );
        }

        // Found with the handset up, then the phone's Call key re-sends its
        // stored number (a burst, hook bit held: 12-03) as the first report:
        // dialled once, no call press.
        let mut b = mp45_buttons();
        let (last, outs) = send_keys(&mut b, TEST_NUMBER, &[HOOK], IDLE, t0, 0, 1);
        assert!(all_presses(&outs).is_empty(), "{outs:?}");
        assert_eq!(b.tick(IDLE, at(t0, last + 150)).keys, vec![dial(TEST_NUMBER)]);

        // A phone whose keys come in reports without the hook bit: the number
        // waits for its lift with the handset's place unknown, and the first
        // hook report (up) is that lift.
        let mut b = mp45_buttons();
        let keys_only = Carries {
            keys: true,
            ..Default::default()
        };
        let mut ms = 0;
        for u in usages_of(TEST_NUMBER) {
            let _ = b.report(keys_only, &[u], IDLE, at(t0, ms));
            let _ = b.report(keys_only, &[], IDLE, at(t0, ms));
            ms += 1;
        }
        let last = ms - 1;
        assert!(b.tick(IDLE, at(t0, last + 150)).keys.is_empty(), "not known to be up");
        let lift = b.report(mp45(), &[HOOK], IDLE, at(t0, last + 500));
        assert_eq!(lift.keys, vec![dial(TEST_NUMBER)]);
        assert!(lift.presses.is_empty(), "{lift:?}");
    }

    #[test]
    fn g30_call_signals_arm_only_from_the_phone_page_and_clear_from_the_tab_that_armed() {
        assert_eq!(call_signal_rule(true, true, false), (true, true), "armed and remembered");
        assert_eq!(call_signal_rule(true, true, true), (true, true));
        assert_eq!(call_signal_rule(true, false, false), (true, false), "the Phone page clears");
        assert_eq!(
            call_signal_rule(false, true, true),
            (false, false),
            "off /voice nothing arms, not even the tab that armed"
        );
        assert_eq!(call_signal_rule(false, true, false), (false, false));
        assert_eq!(
            call_signal_rule(false, false, true),
            (true, false),
            "its 'call over' after leaving /voice still counts"
        );
        assert_eq!(
            call_signal_rule(false, false, false),
            (false, false),
            "no other tab clears"
        );
    }

    #[test]
    fn single_keys_during_a_call_become_tones_one_each() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        b.begin_state(LIVE, None, None, at(t0, 0));
        // A key, then the next one before the first one's timer ran: the
        // first goes out first, in order.
        let one = b.report(mp45(), &[HOOK, 0xB1], LIVE, at(t0, 1000));
        assert!(one.keys.is_empty());
        let _ = b.report(mp45(), &[HOOK], LIVE, at(t0, 1080));
        let two = b.report(mp45(), &[HOOK, TEL_PHONE_KEY_STAR], LIVE, at(t0, 1300));
        assert_eq!(two.keys, vec![KeyAction::Dtmf('1')], "a late timer: the first first");
        let _ = b.report(mp45(), &[HOOK], LIVE, at(t0, 1400));
        assert_eq!(b.tick(LIVE, at(t0, 1350)).keys, vec![KeyAction::Dtmf('*')]);
        // A key held down across reports is one tone.
        let held = b.report(mp45(), &[HOOK, TEL_PHONE_KEY_POUND], LIVE, at(t0, 2000));
        assert!(held.keys.is_empty());
        let again = b.report(mp45(), &[HOOK, TEL_PHONE_KEY_POUND], LIVE, at(t0, 2010));
        assert!(again.keys.is_empty() && again.key_notes.is_empty(), "the same press");
        assert_eq!(b.tick(LIVE, at(t0, 2050)).keys, vec![KeyAction::Dtmf('#')]);
        // A tone still held back when the call ends is dropped.
        let _ = b.report(mp45(), &[HOOK], LIVE, at(t0, 2100));
        let _ = b.report(mp45(), &[HOOK, 0xB5], LIVE, at(t0, 3000));
        b.begin_state(IDLE, None, None, at(t0, 3010));
        assert!(b.tick(IDLE, at(t0, 3050)).keys.is_empty());
    }

    #[test]
    fn keys_during_outbound_ringback_are_tones_for_the_page_to_judge() {
        // VISTA's state is active from the moment a call starts connecting
        // (CALL_ACTIVE at onConnecting): a key is handed over as a tone and
        // the page sends it only on a connected call.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.begin_state(LIVE, None, None, at(t0, 0));
        let _ = b.report(mp45(), &[0xB7], LIVE, at(t0, 500));
        assert_eq!(b.tick(LIVE, at(t0, 550)).keys, vec![KeyAction::Dtmf('7')]);
    }

    #[test]
    fn a_headset_without_keys_never_dials_or_times_anything() {
        let t0 = Instant::now();
        let (mut b, carries) = toggle_headset();
        let tap = b.report(carries, &[HOOK, 0xB5], IDLE, at(t0, 0));
        assert_eq!(tap.presses, vec![Press::Call]);
        assert!(tap.keys.is_empty() && tap.key_notes.is_empty());
        assert_eq!(tap.wake, None);
    }

    // ── Logs never carry a typed number (G10) ──

    #[test]
    fn keypad_keys_reach_the_log_only_as_key() {
        for u in TEL_PHONE_KEY_0..=TEL_PHONE_KEY_LAST {
            assert_eq!(usage_for_log(TELEPHONY_PAGE, u), "key", "{u:#x}");
        }
        assert_eq!(usage_for_log(TELEPHONY_PAGE, HOOK), "0b:20");
        assert_eq!(usage_for_log(TELEPHONY_PAGE, LINE_BUSY), "0b:97");
        assert_eq!(usage_for_log(0x09, 0x07), "09:07", "the Button page is not a keypad");
        assert_eq!(usage_for_log(0xFF30, 0xB5), "ff30:b5", "only the Telephony page's keys");
        assert_eq!(usages_for_log(&[]), "");
        assert_eq!(
            usages_for_log(&[(TELEPHONY_PAGE, HOOK), (TELEPHONY_PAGE, 0xB5)]),
            "0b:20 key"
        );
    }

    #[test]
    fn no_log_line_built_from_a_keypad_report_carries_a_digit() {
        // Replays the 12-03 burst (and one with the hook held) through the
        // log formatting and the keypad: the usage text of a keypad report,
        // every note, and every fixed log text the shell writes for the
        // keypad hold no digit at all.
        let has_digit = |s: &str| s.chars().any(|c| c.is_ascii_digit());
        for number in [TEST_NUMBER, "912025550123", "*#0", "911"] {
            for u in usages_of(number) {
                let text = usages_for_log(&[(TELEPHONY_PAGE, u)]);
                assert!(!has_digit(text.as_str()), "{text}");
                let with_hook = usages_for_log(&[(TELEPHONY_PAGE, HOOK), (TELEPHONY_PAGE, u)]);
                assert_eq!(with_hook, "0b:20 key");
            }
        }
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        let mut notes: Vec<&str> = Vec::new();
        let (last, outs) = send_keys(&mut b, TEST_NUMBER, &[], IDLE, t0, 0, 1);
        notes.extend(outs.iter().flat_map(|o| o.key_notes.iter().copied()));
        let lift = b.report(mp45(), &[HOOK], IDLE, at(t0, last + 1));
        notes.extend(lift.key_notes.iter().copied());
        let end = b.tick(IDLE, at(t0, last + 150));
        notes.extend(end.key_notes.iter().copied());
        assert!(!notes.is_empty());
        let fixed = [
            NOTE_DIAL,
            NOTE_NOT_LIFTED,
            NOTE_PUT_DOWN,
            NOTE_TOO_LONG,
            NOTE_RINGING,
            NOTE_LIVE_BURST,
            NOTE_LIFT_WITH_NUMBER,
            NOTE_CALL_AFTER_DIAL,
            NOTE_DOWN_AFTER_DIAL,
            NOTE_DIAL_AGAIN,
            LOG_DIAL_SENT,
            LOG_DIAL_BUSY,
            LOG_DIAL_NO_TAB,
            LOG_DIAL_NOT_A_NUMBER,
            LOG_TONE_SENT,
            LOG_TONE_NO_CALL,
        ];
        let codes = ["no-dial", "no-tones"];
        let note_texts: Vec<&str> = codes.iter().filter_map(|c| headset_note(c)).collect();
        assert_eq!(note_texts.len(), codes.len());
        for line in notes.iter().chain(fixed.iter()).chain(note_texts.iter()) {
            assert!(!has_digit(*line), "{line}");
        }
    }

    #[test]
    fn dial_and_dtmf_scripts_are_exactly_the_contract() {
        assert_eq!(
            dial_script(TEST_NUMBER).as_deref(),
            Some("try{var w=window;if(typeof w.__VISTA_HEADSET_DIAL==='function'){w.__VISTA_HEADSET_DIAL(\"2025550123\")}else{w.open('https://vista-desktop.invalid/__headset_note__/no-dial')}}catch(e){}")
        );
        assert!(dial_script("*#9").is_some());
        assert_eq!(dial_script(""), None);
        assert_eq!(dial_script("202-555-0123"), None, "only keypad keys");
        assert_eq!(dial_script("12\");alert(1);(\""), None, "nothing can break out");
        assert_eq!(dial_script(&"1".repeat(MAX_KEYS + 1)), None);
        assert_eq!(
            dtmf_script('5').as_deref(),
            Some("try{var w=window;if(typeof w.__VISTA_HEADSET_DTMF==='function'){w.__VISTA_HEADSET_DTMF(\"5\")}else{w.open('https://vista-desktop.invalid/__headset_note__/no-tones')}}catch(e){}")
        );
        assert!(dtmf_script('*').is_some() && dtmf_script('#').is_some());
        assert_eq!(dtmf_script('A'), None);
        assert_eq!(dtmf_script('"'), None);
        assert!(HEADSET_NOTE_SENTINEL.starts_with("https://vista-desktop.invalid/"));
        assert_eq!(headset_note("anything else"), None);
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
    fn an_on_off_mute_control_asks_for_its_own_state() {
        let t0 = Instant::now();
        let mut b = Buttons::new(false);
        b.hook.assume(true);
        let carries = Carries {
            mute: true,
            mute_absolute: true,
            ..Default::default()
        };
        assert_eq!(b.report(carries, &[MUTE], LIVE, at(t0, 0)).mute_request, Some(true));
        assert!(!b.mute, "the light waits for the page");
        assert_eq!(
            b.report(carries, &[MUTE], LIVE, at(t0, 10)).mute_request,
            None,
            "unchanged: asks nothing"
        );
        assert_eq!(b.report(carries, &[], LIVE, at(t0, 20)).mute_request, Some(false));
        assert!(!b.mute);
        assert_eq!(
            b.report(carries, &[MUTE], IDLE, at(t0, 30)).mute_request,
            None,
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
        assert_eq!(other.mute_request, None, "a report about another control asks nothing");
        assert!(b.mute, "still muted");
        // The person mutes and unmutes on the headset itself: those ask.
        assert_eq!(
            b.report(carries, &[HOOK, MUTE], LIVE, at(t0, 20)).mute_request,
            Some(true)
        );
        let off = b.report(carries, &[HOOK], LIVE, at(t0, 30));
        assert_eq!(off.mute_request, Some(false));
        assert!(b.mute, "the light waits for the page's answer");
        assert!(b.set_mute_from_call(false, LIVE));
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
    fn a_mute_press_asks_the_page_and_its_echo_does_not_loop() {
        // MP45 mute press (relative 0x2F) on a live call → the shell asks the
        // page (mute_script(true)) → Amazon mutes → the page calls
        // __VISTA_CALL_MUTED(true) → set_mute_from_call: the light comes on.
        // The page's later echoes change nothing.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        b.hook.sent(true);
        b.hook.call_live(true, at(t0, 0));
        let press = b.report(mp45(), &[HOOK, MUTE], LIVE, at(t0, 1000));
        assert_eq!(press.mute_request, Some(true));
        assert!(press.presses.is_empty(), "mute is never a call press");
        assert!(!b.mute && !b.lights(LIVE).mute, "the light waits for the page");
        assert_eq!(
            mute_script(true),
            "try{var w=window;if(typeof w.__VISTA_HEADSET_MUTE==='function'){w.__VISTA_HEADSET_MUTE(true)}}catch(e){}"
        );
        let release = b.report(mp45(), &[HOOK], LIVE, at(t0, 1001));
        assert_eq!(release.mute_request, None, "the release asks nothing");
        assert!(b.set_mute_from_call(true, LIVE), "Amazon muted: the light comes on");
        assert!(b.lights(LIVE).mute);
        assert!(!b.set_mute_from_call(true, LIVE), "the page's echo is no change");
        assert_eq!(b.mute_unanswered(at(t0, 1000)), None, "answered: nothing to log");
        // Unmuted on screen: the light follows; the next press asks to mute.
        assert!(b.set_mute_from_call(false, LIVE));
        assert!(!b.lights(LIVE).mute);
        let again = b.report(mp45(), &[HOOK, MUTE], LIVE, at(t0, 3000));
        assert_eq!(again.mute_request, Some(true));
    }

    #[test]
    fn two_quick_presses_before_the_answer_ask_the_same_thing() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        b.hook.call_live(true, at(t0, 0));
        assert_eq!(
            b.report(mp45(), &[HOOK, MUTE], LIVE, at(t0, 100)).mute_request,
            Some(true)
        );
        assert_eq!(b.report(mp45(), &[HOOK], LIVE, at(t0, 101)).mute_request, None);
        assert_eq!(
            b.report(mp45(), &[HOOK, MUTE], LIVE, at(t0, 300)).mute_request,
            Some(true),
            "a bounce or a second press can't undo the mute it asked for"
        );
    }

    #[test]
    fn an_old_page_never_answers_so_the_mute_light_never_comes_on() {
        // A page without __VISTA_HEADSET_MUTE / __VISTA_CALL_MUTED: the press
        // asks, nobody answers, and MUTE_ANSWER later the shell logs it.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        b.hook.call_live(true, at(t0, 0));
        let asked = at(t0, 100);
        assert_eq!(b.report(mp45(), &[HOOK, MUTE], LIVE, asked).mute_request, Some(true));
        assert_eq!(b.mute_unanswered(at(t0, 50)), None, "another request's timer: nothing");
        assert_eq!(b.mute_unanswered(asked), Some(false), "no answer: the light stays off");
        assert_eq!(b.mute_unanswered(asked), None, "logged once");
        assert!(!b.mute && !b.lights(LIVE).mute);
        // Every later press asks again; still nothing lights.
        assert_eq!(b.report(mp45(), &[HOOK], LIVE, at(t0, 101)).mute_request, None);
        let later = at(t0, 2000);
        assert_eq!(b.report(mp45(), &[HOOK, MUTE], LIVE, later).mute_request, Some(true));
        assert_eq!(b.mute_unanswered(later), Some(false));
        assert!(!b.lights(LIVE).mute);
        assert_eq!(MUTE_ANSWER, Duration::from_millis(1000));
    }

    #[test]
    fn a_late_answer_or_a_new_state_ends_the_wait_for_the_mute_answer() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        b.begin_state(LIVE, None, None, at(t0, 0));
        let asked = at(t0, 100);
        assert_eq!(b.report(mp45(), &[HOOK, MUTE], LIVE, asked).mute_request, Some(true));
        assert!(b.set_mute_from_call(true, LIVE), "answered");
        assert_eq!(b.mute_unanswered(asked), None);
        assert!(b.lights(LIVE).mute);
        // A request still waiting when the call ends is dropped, not logged.
        b.report(mp45(), &[HOOK], LIVE, at(t0, 101));
        let second = at(t0, 2000);
        assert_eq!(b.report(mp45(), &[HOOK, MUTE], LIVE, second).mute_request, Some(false));
        b.begin_state(IDLE, Some(false), None, at(t0, 2100));
        assert_eq!(b.mute_unanswered(second), None);
        assert!(!b.mute);
    }

    #[test]
    fn a_press_while_an_outgoing_call_still_rings_never_lights_mute() {
        // Audit 12-03: Mute pressed while an outgoing call still rang showed
        // red while the person called later heard everything. Now the page
        // answers with Amazon's real mute: still off, nothing to mute yet.
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        b.begin_state(LIVE, Some(false), None, at(t0, 0));
        let press = b.report(mp45(), &[HOOK, MUTE], LIVE, at(t0, 500));
        assert_eq!(press.mute_request, Some(true));
        assert!(!b.set_mute_from_call(false, LIVE), "Amazon still unmuted: no change");
        assert!(!b.lights(LIVE).mute);
        assert_eq!(b.mute_unanswered(at(t0, 500)), None, "it was answered");
    }

    // ── Hold (C6) ──

    #[test]
    fn the_hold_light_follows_the_page_only_on_a_live_call() {
        let mut b = mp45_buttons();
        b.hook.assume(true);
        assert!(b.set_held_from_call(true, LIVE));
        assert!(b.held());
        assert!(b.lights(LIVE).hold);
        assert!(!b.set_held_from_call(true, LIVE), "the same again: no change");
        assert!(!b.lights(RING).hold && !b.lights(IDLE).hold, "never without a live call");
        assert!(b.set_held_from_call(false, LIVE));
        assert!(!b.lights(LIVE).hold);
        assert!(!b.set_held_from_call(true, RING), "not while ringing");
        assert!(!b.set_held_from_call(true, IDLE), "not between calls");
        assert!(!b.held());
        assert!(!lights_for(LIVE, false).hold, "lights_for never sets it");
    }

    #[test]
    fn a_desk_phone_held_with_its_handset_down_shows_no_off_hook() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        b.hook.sent(true);
        b.hook.call_live(true, at(t0, 0));
        assert!(b.set_held_from_call(true, LIVE));
        let up = b.lights(LIVE);
        assert!(up.hold && up.off_hook, "handset up: Off-Hook stays on");
        // Put down with the caller on hold: the page gets its hang-up press
        // and keeps the hold (owner 2026-12-03); the phone shows Hold only.
        let down = b.report(mp45(), &[], LIVE, at(t0, 5000));
        assert_eq!(down.presses, vec![Press::Hangup]);
        let l = b.lights(LIVE);
        assert!(l.hold && !l.off_hook, "held, handset down: Off-Hook off");
        assert!(!l.ring);
        // Handset position unknown (found mid-call, nothing reported yet):
        // treated as down.
        let mut found = Buttons::with_hook(HookKind::Cradle);
        found.found(LIVE, None, Some(true), at(t0, 0));
        let l = found.lights(LIVE);
        assert!(l.hold && !l.off_hook);
        // A headset keeps Off-Hook on while held: only a cradle has a handset.
        let mut headset = Buttons::new(false);
        headset.hook.assume(false);
        assert!(headset.set_held_from_call(true, LIVE));
        let l = headset.lights(LIVE);
        assert!(l.hold && l.off_hook);
    }

    #[test]
    fn lifting_the_handset_with_the_caller_on_hold_resumes() {
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        b.hook.sent(true);
        b.hook.call_live(true, at(t0, 0));
        assert!(b.set_held_from_call(true, LIVE));
        let down = b.report(mp45(), &[], LIVE, at(t0, 4000));
        assert_eq!(down.presses, vec![Press::Hangup]);
        // The shell writes the lights: Off-Hook off while held and down.
        let off_hook = b.lights(LIVE).off_hook;
        b.hook.sent(off_hook);
        let lift = b.report(mp45(), &[HOOK], LIVE, at(t0, 9000));
        assert_eq!(lift.presses, vec![Press::Resume]);
        assert!(!lift.answering);
        assert!(lift.keys.is_empty() && lift.key_notes.is_empty());
        let l = b.lights(LIVE);
        assert!(
            l.off_hook && l.hold,
            "handset up: Off-Hook back on at once, Hold until the page says otherwise"
        );
        assert_eq!(press_kind(Press::Resume, false), "resume");
        assert_eq!(press_kind(Press::Resume, true), "resume");
        // The page takes the caller off hold and says so.
        assert!(b.set_held_from_call(false, LIVE));
        assert!(!b.lights(LIVE).hold);
        // Put down again, no longer held: an ordinary hang-up.
        let end = b.report(mp45(), &[], LIVE, at(t0, 20000));
        assert_eq!(end.presses, vec![Press::Hangup]);
    }

    #[test]
    fn lifting_with_no_caller_on_hold_is_never_a_resume() {
        let t0 = Instant::now();
        // VISTA's call answered on screen (Off-Hook on): lifting catches up.
        let mut b = mp45_buttons();
        b.hook.sent(true);
        b.hook.call_live(true, at(t0, 0));
        let lift = b.report(mp45(), &[HOOK], LIVE, at(t0, 1000));
        assert!(lift.presses.is_empty(), "{lift:?}");
        // No live call: the page's hold is ignored; a lift is a call press.
        let mut idle = mp45_buttons();
        assert!(!idle.set_held_from_call(true, IDLE));
        let lift = idle.report(mp45(), &[HOOK], IDLE, at(t0, 1000));
        assert_eq!(lift.presses, vec![Press::Call]);
        // A headset's tap on hold stays a call press: only a cradle resumes.
        let mut headset = Buttons::new(false);
        headset.hook.assume(true);
        headset.hook.sent(true);
        headset.hook.call_live(true, at(t0, 0));
        assert!(headset.set_held_from_call(true, LIVE));
        let hook_only = Carries {
            hook: true,
            ..Default::default()
        };
        let tap = headset.report(hook_only, &[], LIVE, at(t0, 5000));
        assert_eq!(tap.presses, vec![Press::Call]);
    }

    #[test]
    fn the_gate_never_lets_a_bounce_take_a_caller_back_and_hang_up() {
        let t0 = Instant::now();
        let mut gate = PressGate::new();
        assert!(gate.allow_press(Press::Resume, at(t0, 0)));
        assert!(
            !gate.allow_press(Press::Hangup, at(t0, 30)),
            "a bounce right after taking the caller back"
        );
        assert!(!gate.allow_press(Press::Hangup, at(t0, 699)));
        assert!(gate.allow_press(Press::Hangup, at(t0, 700)), "put down later: counts");
        assert!(
            !gate.allow_press(Press::Resume, at(t0, 900)),
            "a lift right after a hang-up is merged"
        );
        assert!(gate.allow_press(Press::Resume, at(t0, 1400)));
        // A call press's answer still never holds a hang-up back.
        assert!(gate.allow_press(Press::Call, at(t0, 3000)));
        assert!(gate.allow_press(Press::Hangup, at(t0, 3300)));
    }

    #[test]
    fn press_script_sends_resume_only_to_a_page_that_lists_it() {
        let s = press_script("resume", None);
        assert!(s.contains(r#"k="resume""#), "{s}");
        assert!(
            s.contains(
                "if(k==='resume'&&!(Array.isArray(f.kinds)&&f.kinds.indexOf('resume')>=0)){k=''}"
            ),
            "an older page gets nothing at all: {s}"
        );
        assert!(s.contains("if(k){w.__VISTA_HEADSET_BUTTON(k,id)}"), "{s}");
        // The pop-up hooks only take 'call' or 'reject': never a 'resume'.
        assert!(s.contains("else if(id&&k==='call'&&"));
        assert!(s.contains("else if(id&&k==='reject'&&"));
    }

    #[test]
    fn a_new_state_is_off_hold_unless_the_page_says_held() {
        assert!(!held_at_start(LIVE, None), "an older page never reports holds");
        assert!(!held_at_start(LIVE, Some(false)));
        assert!(held_at_start(LIVE, Some(true)));
        assert!(!held_at_start(RING, Some(true)), "never while ringing");
        assert!(!held_at_start(IDLE, Some(true)), "never between calls");
        let t0 = Instant::now();
        let mut b = mp45_buttons();
        b.hook.assume(true);
        b.begin_state(LIVE, Some(true), Some(true), at(t0, 0));
        assert!(b.mute && b.held());
        let l = b.lights(LIVE);
        assert!(l.mute && l.hold && l.off_hook);
        b.begin_state(IDLE, Some(true), Some(true), at(t0, 10));
        assert!(!b.mute && !b.held());
        assert_eq!(b.lights(IDLE), Lights::default());
    }

    // ── A device found mid-call (G23) ──

    #[test]
    fn g23_a_phone_found_mid_call_never_hangs_up_by_itself() {
        let t0 = Instant::now();
        let mut b = Buttons::with_hook(HookKind::Cradle);
        b.found(LIVE, Some(true), None, at(t0, 0));
        assert!(b.mute, "the call's mute as the page last said");
        b.hook.sent(true);
        // Back after a replug, still booting or idle: it reports on-hook.
        let first = b.report(mp45(), &[], LIVE, at(t0, 100));
        assert!(first.presses.is_empty(), "the first report only teaches: {first:?}");
        // Even a handset assumed up, never reported up since it was found,
        // can't make a put-down a hang-up.
        b.hook.assume(true);
        let stale = b.report(mp45(), &[], LIVE, at(t0, 200));
        assert!(stale.presses.is_empty(), "never seen up since it was found");
        // The person lifts the handset (catching up with Off-Hook), then puts
        // it down: that hangs up.
        let up = b.report(mp45(), &[HOOK], LIVE, at(t0, 3000));
        assert!(up.presses.is_empty(), "{up:?}");
        let down = b.report(mp45(), &[], LIVE, at(t0, 6000));
        assert_eq!(down.presses, vec![Press::Hangup]);
    }

    #[test]
    fn a_phone_found_while_idle_counts_its_first_lift() {
        let t0 = Instant::now();
        let mut b = Buttons::with_hook(HookKind::Cradle);
        b.found(IDLE, Some(true), Some(true), at(t0, 0));
        assert!(!b.mute && !b.held(), "nothing carried between calls");
        let lift = b.report(mp45(), &[HOOK], RING, at(t0, 100));
        assert_eq!(lift.presses, vec![Press::Call]);
        assert!(lift.answering);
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
