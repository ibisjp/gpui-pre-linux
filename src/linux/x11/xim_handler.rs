// Modified by ibis inc. for ibisOffice (2026-12-01, #349): the input style of the input
// context is chosen from the styles the XIM server offers (on-the-spot when it has
// PreeditCallbacks, otherwise over-the-spot) instead of always asking for PreeditCallbacks.
use std::default::Default;

use x11rb::protocol::{Event, xproto};
use xim::{AHashMap, AttributeName, Client, ClientError, ClientHandler, InputStyle};

pub enum XimCallbackEvent {
    XimXEvent(x11rb::protocol::Event),
    XimPreeditEvent(xproto::Window, String),
    XimCommitEvent(xproto::Window, String),
}

/// Reads the server's `QueryInputStyle` value: `n_styles: u16`, an unused `u16`, then
/// `n_styles` styles of `u32` (little endian, as the connection of this client is).
pub fn parse_input_styles(bytes: &[u8]) -> Vec<InputStyle> {
    let Some(head) = bytes.get(..4) else {
        return Vec::new();
    };
    let count = u16::from_le_bytes([head[0], head[1]]) as usize;
    bytes[4..]
        .chunks_exact(4)
        .take(count)
        .map(|c| InputStyle::from_bits_truncate(u32::from_le_bytes([c[0], c[1], c[2], c[3]])))
        .collect()
}

/// Chooses the input style for the input context from the styles the server offers.
/// On-the-spot (PreeditCallbacks: the application draws the preedit in the document) when
/// the server offers it, as before; otherwise over-the-spot (PreeditPosition: the server
/// draws the preedit at the XNSpotLocation we give it at the caret). Only styles that need
/// no status area or status callbacks are usable. The result is always one the server
/// offered, except when it offers nothing usable: then PreeditCallbacks, the old behaviour.
pub fn choose_input_style(offered: &[InputStyle]) -> InputStyle {
    let status_ok = [
        InputStyle::empty(),
        InputStyle::STATUS_NOTHING,
        InputStyle::STATUS_NONE,
    ];
    for preedit in [InputStyle::PREEDIT_CALLBACKS, InputStyle::PREEDIT_POSITION] {
        for status in status_ok {
            let wanted = preedit | status;
            if offered.contains(&wanted) {
                return wanted;
            }
        }
    }
    InputStyle::PREEDIT_CALLBACKS
}

pub struct XimHandler {
    pub input_style: InputStyle,
    pub im_id: u16,
    pub ic_id: u16,
    pub connected: bool,
    pub window: xproto::Window,
    pub last_callback_event: Option<XimCallbackEvent>,
}

impl XimHandler {
    pub fn new() -> Self {
        Self {
            input_style: InputStyle::PREEDIT_CALLBACKS,
            im_id: Default::default(),
            ic_id: Default::default(),
            connected: false,
            window: Default::default(),
            last_callback_event: None,
        }
    }
}

impl<C: Client<XEvent = xproto::KeyPressEvent>> ClientHandler<C> for XimHandler {
    fn handle_connect(&mut self, client: &mut C) -> Result<(), ClientError> {
        client.open("C")
    }

    fn handle_open(&mut self, client: &mut C, input_method_id: u16) -> Result<(), ClientError> {
        self.im_id = input_method_id;

        client.get_im_values(input_method_id, &[AttributeName::QueryInputStyle])
    }

    fn handle_get_im_values(
        &mut self,
        client: &mut C,
        input_method_id: u16,
        attributes: AHashMap<AttributeName, Vec<u8>>,
    ) -> Result<(), ClientError> {
        if let Some(bytes) = attributes.get(&AttributeName::QueryInputStyle) {
            self.input_style = choose_input_style(&parse_input_styles(bytes));
        }
        let ic_attributes = client
            .build_ic_attributes()
            .push(AttributeName::InputStyle, self.input_style)
            .push(AttributeName::ClientWindow, self.window)
            .push(AttributeName::FocusWindow, self.window)
            .build();
        client.create_ic(input_method_id, ic_attributes)
    }

    fn handle_create_ic(
        &mut self,
        _client: &mut C,
        _input_method_id: u16,
        input_context_id: u16,
    ) -> Result<(), ClientError> {
        self.connected = true;
        self.ic_id = input_context_id;
        Ok(())
    }

    fn handle_commit(
        &mut self,
        _client: &mut C,
        _input_method_id: u16,
        _input_context_id: u16,
        text: &str,
    ) -> Result<(), ClientError> {
        self.last_callback_event = Some(XimCallbackEvent::XimCommitEvent(
            self.window,
            String::from(text),
        ));
        Ok(())
    }

    fn handle_forward_event(
        &mut self,
        _client: &mut C,
        _input_method_id: u16,
        _input_context_id: u16,
        _flag: xim::ForwardEventFlag,
        xev: C::XEvent,
    ) -> Result<(), ClientError> {
        match xev.response_type {
            x11rb::protocol::xproto::KEY_PRESS_EVENT => {
                self.last_callback_event = Some(XimCallbackEvent::XimXEvent(Event::KeyPress(xev)));
            }
            x11rb::protocol::xproto::KEY_RELEASE_EVENT => {
                self.last_callback_event =
                    Some(XimCallbackEvent::XimXEvent(Event::KeyRelease(xev)));
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_close(&mut self, client: &mut C, _input_method_id: u16) -> Result<(), ClientError> {
        client.disconnect()
    }

    fn handle_preedit_draw(
        &mut self,
        _client: &mut C,
        _input_method_id: u16,
        _input_context_id: u16,
        _caret: i32,
        _chg_first: i32,
        _chg_len: i32,
        _status: xim::PreeditDrawStatus,
        preedit_string: &str,
        _feedbacks: Vec<xim::Feedback>,
    ) -> Result<(), ClientError> {
        // XIMReverse: 1, XIMPrimary: 8, XIMTertiary: 32: selected text
        // XIMUnderline: 2, XIMSecondary: 16: underlined text
        // XIMHighlight: 4: normal text
        // XIMVisibleToForward: 64, XIMVisibleToBackward: 128, XIMVisibleCenter: 256: text align position
        // XIMPrimary, XIMHighlight, XIMSecondary, XIMTertiary are not specified,
        // but interchangeable as above
        // Currently there's no way to support these.
        self.last_callback_event = Some(XimCallbackEvent::XimPreeditEvent(
            self.window,
            String::from(preedit_string),
        ));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(styles: &[u32]) -> Vec<u8> {
        let mut v = (styles.len() as u16).to_le_bytes().to_vec();
        v.extend([0, 0]);
        for s in styles {
            v.extend(s.to_le_bytes());
        }
        v
    }

    #[test]
    fn the_style_list_is_read() {
        let got = parse_input_styles(&bytes(&[0x0104, 0x0808]));
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].bits(), 0x0104);
        assert!(parse_input_styles(&[1]).is_empty());
        assert!(parse_input_styles(&[]).is_empty());
    }

    #[test]
    fn a_server_with_callbacks_keeps_on_the_spot() {
        let got = parse_input_styles(&bytes(&[0x0004, 0x0002, 0x0408]));
        assert_eq!(choose_input_style(&got), InputStyle::PREEDIT_CALLBACKS);
        let got = parse_input_styles(&bytes(&[0x0404, 0x0402]));
        assert_eq!(
            choose_input_style(&got),
            InputStyle::PREEDIT_CALLBACKS | InputStyle::STATUS_NOTHING
        );
    }

    #[test]
    fn a_server_without_callbacks_falls_to_over_the_spot() {
        // What fcitx5 5.1.7 offers.
        let got = parse_input_styles(&bytes(&[0x0104, 0x0404, 0x0804, 0x0408, 0x0808]));
        assert_eq!(
            choose_input_style(&got),
            InputStyle::PREEDIT_POSITION | InputStyle::STATUS_NOTHING
        );
        let got = parse_input_styles(&bytes(&[0x0104, 0x0808]));
        assert_eq!(choose_input_style(&got), InputStyle::PREEDIT_CALLBACKS);
    }

    #[test]
    fn callbacks_with_a_status_callback_only_is_not_usable() {
        let got = parse_input_styles(&bytes(&[0x0202, 0x0004]));
        assert_eq!(choose_input_style(&got), InputStyle::PREEDIT_POSITION);
    }
}
