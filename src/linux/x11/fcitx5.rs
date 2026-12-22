// Modified by ibis inc. for ibisOffice (2026-12-22, #349): Fcitx5 D-Bus InputMethod1/InputContext1
// client for X11 so composing text (preedit) is rendered inline in the document even under Fcitx5's
// default XIM configuration (UseOnTheSpot=False), and clicking another line commits the composition.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use calloop::ping::Ping;
use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator};
use zbus::zvariant::OwnedObjectPath;

const FCITX5_SERVICES: &[&str] = &["org.freedesktop.portal.Fcitx", "org.fcitx.Fcitx5"];
const FCITX5_IM_PATH: &str = "/org/freedesktop/portal/inputmethod";
const FCITX5_IM_IFACE: &str = "org.fcitx.Fcitx.InputMethod1";
const FCITX5_IC_IFACE: &str = "org.fcitx.Fcitx.InputContext1";

/// Fcitx5 capability flags (`fcitx-utils/capabilityflags.h`).
const CAP_PREEDIT: u64 = 1 << 1;
const CAP_FORMATTED_PREEDIT: u64 = 1 << 4;
const CAP_CLIENT_UNFOCUS_COMMIT: u64 = 1 << 5;

/// Capabilities declared to Fcitx5: inline formatted preedit and commit-on-unfocus, without
/// claiming `ClientSideUi` (1 << 0) so Fcitx5 still draws its own candidate popup.
pub(crate) const FCITX5_CAPABILITIES: u64 =
    CAP_PREEDIT | CAP_FORMATTED_PREEDIT | CAP_CLIENT_UNFOCUS_COMMIT;

const COMMIT_WAIT_TIMEOUT: Duration = Duration::from_millis(80);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fcitx5Event {
    Commit(String),
    Preedit(String),
    ForwardKey {
        keyval: u32,
        state: u32,
        is_release: bool,
    },
}

/// Pure decision function: use Fcitx5 D-Bus when any standard X11 IM env var selects Fcitx.
pub(crate) fn should_use_fcitx5_dbus_from(
    gtk: Option<&str>,
    qt: Option<&str>,
    xmodifiers: Option<&str>,
) -> bool {
    let mentions_fcitx = |val: Option<&str>| {
        val.is_some_and(|v| v.to_ascii_lowercase().contains("fcitx"))
    };
    mentions_fcitx(gtk) || mentions_fcitx(qt) || mentions_fcitx(xmodifiers)
}

fn should_use_fcitx5_dbus() -> bool {
    let gtk = std::env::var("GTK_IM_MODULE").ok();
    let qt = std::env::var("QT_IM_MODULE").ok();
    let xmod = std::env::var("XMODIFIERS").ok();
    should_use_fcitx5_dbus_from(gtk.as_deref(), qt.as_deref(), xmod.as_deref())
}

/// Convert a Fcitx5 `ForwardKey` keysym and modifier state into a GPUI `Keystroke`.
pub(crate) fn keystroke_from_fcitx_forward(
    keysym: xkbcommon::xkb::Keysym,
    modifiers: gpui::Modifiers,
) -> gpui::Keystroke {
    use xkbcommon::xkb::Keysym;
    let (key, key_char) = match keysym {
        Keysym::Return | Keysym::KP_Enter => ("enter".to_string(), None),
        Keysym::Escape => ("escape".to_string(), None),
        Keysym::BackSpace => ("backspace".to_string(), None),
        Keysym::Delete | Keysym::KP_Delete => ("delete".to_string(), None),
        Keysym::Tab | Keysym::ISO_Left_Tab => ("tab".to_string(), None),
        Keysym::space => ("space".to_string(), Some(" ".to_string())),
        Keysym::Left | Keysym::KP_Left => ("left".to_string(), None),
        Keysym::Right | Keysym::KP_Right => ("right".to_string(), None),
        Keysym::Up | Keysym::KP_Up => ("up".to_string(), None),
        Keysym::Down | Keysym::KP_Down => ("down".to_string(), None),
        Keysym::Home | Keysym::KP_Home => ("home".to_string(), None),
        Keysym::End | Keysym::KP_End => ("end".to_string(), None),
        Keysym::Prior | Keysym::KP_Prior => ("pageup".to_string(), None),
        Keysym::Next | Keysym::KP_Next => ("pagedown".to_string(), None),
        other => {
            let ch = other.key_char();
            let key = ch
                .map(|c| c.to_lowercase().to_string())
                .unwrap_or_else(|| xkbcommon::xkb::keysym_get_name(other).to_lowercase());
            let key_char = ch.filter(|c| !c.is_control()).map(|c| c.to_string());
            (key, key_char)
        }
    };
    gpui::Keystroke {
        modifiers,
        key,
        key_char,
    }
}

/// Concatenate the formatted preedit segments `a(si)` from `UpdateFormattedPreedit`.
pub(crate) fn join_formatted_preedit(segments: &[(String, i32)]) -> String {
    let mut out = String::new();
    for (text, _format) in segments {
        out.push_str(text);
    }
    out
}

pub(crate) struct Fcitx5Client {
    conn: Connection,
    service: &'static str,
    ic_path: OwnedObjectPath,
    rx: mpsc::Receiver<Fcitx5Event>,
}

impl Fcitx5Client {
    /// Connect to Fcitx5 over the session D-Bus if the environment selects Fcitx5 and Fcitx5 is
    /// reachable. Returns `None` for IBus, no-IME, or when Fcitx5 is not running (falling back to XIM).
    pub(crate) fn connect(ping: Ping) -> Option<Self> {
        if !should_use_fcitx5_dbus() {
            return None;
        }
        let conn = Connection::session().ok()?;
        let args: &[(&str, &str)] = &[("program", "ibisOffice")];

        let mut created: Option<(&'static str, OwnedObjectPath)> = None;
        for &service in FCITX5_SERVICES {
            let reply = conn.call_method(
                Some(service),
                FCITX5_IM_PATH,
                Some(FCITX5_IM_IFACE),
                "CreateInputContext",
                &(args,),
            );
            if let Ok(msg) = reply
                && let Ok((path, _uuid)) = msg.body().deserialize::<(OwnedObjectPath, Vec<u8>)>()
            {
                created = Some((service, path));
                break;
            }
        }
        let (service, ic_path) = created?;

        if let Err(err) = conn.call_method(
            Some(service),
            ic_path.as_str(),
            Some(FCITX5_IC_IFACE),
            "SetCapability",
            &(FCITX5_CAPABILITIES,),
        ) {
            log::warn!("Fcitx5 SetCapability failed: {err:?}");
            return None;
        }

        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(FCITX5_IC_IFACE)
            .ok()?
            .path(ic_path.as_str())
            .ok()?
            .build();
        let iter = MessageIterator::for_match_rule(rule, &conn, Some(64)).ok()?;

        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("gpui-fcitx5-dbus".to_string())
            .spawn(move || {
                for msg_res in iter {
                    let Ok(msg) = msg_res else {
                        break;
                    };
                    let header = msg.header();
                    let Some(member) = header.member() else {
                        continue;
                    };
                    let event = match member.as_str() {
                        "CommitString" => msg
                            .body()
                            .deserialize::<String>()
                            .ok()
                            .map(Fcitx5Event::Commit),
                        "UpdateFormattedPreedit" => msg
                            .body()
                            .deserialize::<(Vec<(String, i32)>, i32)>()
                            .ok()
                            .map(|(segments, _cursor)| {
                                Fcitx5Event::Preedit(join_formatted_preedit(&segments))
                            }),
                        "ForwardKey" => msg
                            .body()
                            .deserialize::<(u32, u32, bool)>()
                            .ok()
                            .map(|(keyval, state, is_release)| Fcitx5Event::ForwardKey {
                                keyval,
                                state,
                                is_release,
                            }),
                        _ => None,
                    };
                    if let Some(ev) = event {
                        if tx.send(ev).is_err() {
                            break;
                        }
                        ping.ping();
                    }
                }
            })
            .ok()?;

        Some(Self {
            conn,
            service,
            ic_path,
            rx,
        })
    }

    pub(crate) fn focus_in(&self) {
        let _ = self.conn.call_method(
            Some(self.service),
            self.ic_path.as_str(),
            Some(FCITX5_IC_IFACE),
            "FocusIn",
            &(),
        );
    }

    pub(crate) fn focus_out(&self) {
        let _ = self.conn.call_method(
            Some(self.service),
            self.ic_path.as_str(),
            Some(FCITX5_IC_IFACE),
            "FocusOut",
            &(),
        );
    }

    pub(crate) fn set_cursor_rect(&self, x: i32, y: i32, w: i32, h: i32) {
        let _ = self.conn.call_method(
            Some(self.service),
            self.ic_path.as_str(),
            Some(FCITX5_IC_IFACE),
            "SetCursorRect",
            &(x, y, w, h),
        );
    }

    pub(crate) fn process_key_event(
        &self,
        keyval: u32,
        keycode: u32,
        state: u32,
        is_release: bool,
        time: u32,
    ) -> Result<bool, zbus::Error> {
        let reply = self.conn.call_method(
            Some(self.service),
            self.ic_path.as_str(),
            Some(FCITX5_IC_IFACE),
            "ProcessKeyEvent",
            &(keyval, keycode, state, is_release, time),
        )?;
        reply.body().deserialize::<bool>()
    }

    /// Collect all signals received so far without blocking.
    pub(crate) fn drain_events(&self) -> Vec<Fcitx5Event> {
        let mut events = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            events.push(ev);
        }
        events
    }

    /// Commit any active composition synchronously before the app moves focus (e.g. clicking
    /// another line: #349 X8/X9, K0168). Sends `FocusOut` (which triggers `ClientUnfocusCommit`
    /// in Fcitx5), waits briefly for the `CommitString` signal, and re-focuses the context.
    pub(crate) fn commit_composition(&self) -> Option<String> {
        let mut committed = String::new();
        for ev in self.drain_events() {
            if let Fcitx5Event::Commit(text) = ev {
                committed.push_str(&text);
            }
        }
        self.focus_out();
        let deadline = Instant::now() + COMMIT_WAIT_TIMEOUT;
        while Instant::now() < deadline {
            match self.rx.recv_timeout(Duration::from_millis(5)) {
                Ok(Fcitx5Event::Commit(text)) => {
                    committed.push_str(&text);
                    // Drain any immediately queued signals after the commit.
                    for ev in self.drain_events() {
                        if let Fcitx5Event::Commit(more) = ev {
                            committed.push_str(&more);
                        }
                    }
                    break;
                }
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if !committed.is_empty() {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        self.focus_in();
        (!committed.is_empty()).then_some(committed)
    }
}

impl Drop for Fcitx5Client {
    fn drop(&mut self) {
        let _ = self.conn.call_method(
            Some(self.service),
            self.ic_path.as_str(),
            Some(FCITX5_IC_IFACE),
            "DestroyIC",
            &(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fcitx5_env_selection_matches_fcitx_only() {
        assert!(should_use_fcitx5_dbus_from(Some("fcitx"), None, None));
        assert!(should_use_fcitx5_dbus_from(None, Some("fcitx5"), None));
        assert!(should_use_fcitx5_dbus_from(None, None, Some("@im=fcitx")));
        assert!(should_use_fcitx5_dbus_from(None, None, Some("@im=FCITX")));
        assert!(!should_use_fcitx5_dbus_from(Some("ibus"), Some("ibus"), Some("@im=ibus")));
        assert!(!should_use_fcitx5_dbus_from(None, None, None));
        assert!(!should_use_fcitx5_dbus_from(Some(""), Some(""), Some("")));
    }

    #[test]
    fn formatted_preedit_segments_concatenate_in_order() {
        assert_eq!(join_formatted_preedit(&[]), "");
        assert_eq!(
            join_formatted_preedit(&[("ti".to_string(), 0), ("ếng".to_string(), 1)]),
            "tiếng"
        );
    }

    #[test]
    fn capabilities_enable_inline_preedit_and_unfocus_commit_without_client_ui() {
        assert_ne!(FCITX5_CAPABILITIES & CAP_PREEDIT, 0);
        assert_ne!(FCITX5_CAPABILITIES & CAP_FORMATTED_PREEDIT, 0);
        assert_ne!(FCITX5_CAPABILITIES & CAP_CLIENT_UNFOCUS_COMMIT, 0);
        // Must not set ClientSideUi (1 << 0), so Fcitx5 draws its own candidate popup.
        assert_eq!(FCITX5_CAPABILITIES & (1 << 0), 0);
    }
}
