// Modified by ibis inc. for ibisOffice (2026-12-22, #472): parse XSETTINGS v0.5
// (`_XSETTINGS_S<screen>` / `_XSETTINGS_SETTINGS`) to obtain `Gdk/WindowScalingFactor`,
// `Gdk/UnscaledDPI`, and `Xft/DPI` for Linux X11 / XWayland display scaling.

use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::xcb_ffi::XCBConnection;

/// Maximum `_XSETTINGS_SETTINGS` property size to read in 32-bit words (256 KiB).
const MAX_XSETTINGS_WORDS: u32 = 65_536;

/// XSETTINGS value type tags (freedesktop.org XSETTINGS spec v0.5).
const XSETTINGS_TYPE_INTEGER: u8 = 0;
const XSETTINGS_TYPE_STRING: u8 = 1;
const XSETTINGS_TYPE_COLOR: u8 = 2;

/// Query `_XSETTINGS_S<screen_index>` -> `_XSETTINGS_SETTINGS` on X11 and derive a display scale factor.
pub(crate) fn get_xsettings_scale_factor(
    connection: &XCBConnection,
    screen_index: usize,
) -> Option<f32> {
    let selection_name = format!("_XSETTINGS_S{screen_index}");
    let selection_atom = connection
        .intern_atom(true, selection_name.as_bytes())
        .ok()?
        .reply()
        .ok()?
        .atom;
    if selection_atom == x11rb::NONE {
        return None;
    }

    let owner = connection
        .get_selection_owner(selection_atom)
        .ok()?
        .reply()
        .ok()?
        .owner;
    if owner == x11rb::NONE {
        return None;
    }

    let prop_atom = connection
        .intern_atom(true, b"_XSETTINGS_SETTINGS")
        .ok()?
        .reply()
        .ok()?
        .atom;
    if prop_atom == x11rb::NONE {
        return None;
    }

    let reply = connection
        .get_property(false, owner, prop_atom, prop_atom, 0, MAX_XSETTINGS_WORDS)
        .ok()?
        .reply()
        .ok()?;
    if reply.format != 8 || reply.value.is_empty() {
        return None;
    }

    parse_xsettings_scale_factor(&reply.value)
}

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn read_u16(self, bytes: &[u8]) -> Option<u16> {
        let arr: [u8; 2] = bytes.get(..2)?.try_into().ok()?;
        Some(match self {
            Endian::Little => u16::from_le_bytes(arr),
            Endian::Big => u16::from_be_bytes(arr),
        })
    }

    fn read_u32(self, bytes: &[u8]) -> Option<u32> {
        let arr: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
        Some(match self {
            Endian::Little => u32::from_le_bytes(arr),
            Endian::Big => u32::from_be_bytes(arr),
        })
    }

    fn read_i32(self, bytes: &[u8]) -> Option<i32> {
        let arr: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
        Some(match self {
            Endian::Little => i32::from_le_bytes(arr),
            Endian::Big => i32::from_be_bytes(arr),
        })
    }
}

fn pad4(len: usize) -> Option<usize> {
    let rem = len % 4;
    if rem == 0 {
        Some(len)
    } else {
        len.checked_add(4 - rem)
    }
}

/// Parse an XSETTINGS v0.5 binary blob and compute the display scale factor from
/// `Gdk/WindowScalingFactor`, `Gdk/UnscaledDPI`, and `Xft/DPI`.
pub(crate) fn parse_xsettings_scale_factor(data: &[u8]) -> Option<f32> {
    if data.len() < 12 {
        return None;
    }
    let endian = match data[0] {
        b'l' => Endian::Little,
        b'B' => Endian::Big,
        _ => return None,
    };

    let n_settings = endian.read_u32(data.get(8..12)?)? as usize;
    // Each XSETTINGS entry is at least 12 bytes (header + serial + value); reject impossible counts.
    if n_settings > data.len() / 8 {
        return None;
    }

    let mut offset = 12usize;
    let mut window_scaling_factor: Option<i32> = None;
    let mut unscaled_dpi: Option<i32> = None;
    let mut xft_dpi: Option<i32> = None;

    for _ in 0..n_settings {
        let setting_type = *data.get(offset)?;
        let name_len = endian.read_u16(data.get(offset + 2..offset + 4)?)? as usize;
        offset = offset.checked_add(4)?;

        let name_end = offset.checked_add(name_len)?;
        let name = std::str::from_utf8(data.get(offset..name_end)?).ok()?;
        let padded_name = pad4(name_len)?;
        offset = offset.checked_add(padded_name)?;

        // Skip last-change-serial (4 bytes).
        offset = offset.checked_add(4)?;
        if offset > data.len() {
            return None;
        }

        match setting_type {
            XSETTINGS_TYPE_INTEGER => {
                let value = endian.read_i32(data.get(offset..offset + 4)?)?;
                offset = offset.checked_add(4)?;
                match name {
                    "Gdk/WindowScalingFactor" => window_scaling_factor = Some(value),
                    "Gdk/UnscaledDPI" => unscaled_dpi = Some(value),
                    "Xft/DPI" => xft_dpi = Some(value),
                    _ => {}
                }
            }
            XSETTINGS_TYPE_STRING => {
                let str_len = endian.read_u32(data.get(offset..offset + 4)?)? as usize;
                offset = offset.checked_add(4)?;
                let padded_str = pad4(str_len)?;
                let next = offset.checked_add(padded_str)?;
                if next > data.len() {
                    return None;
                }
                offset = next;
            }
            XSETTINGS_TYPE_COLOR => {
                let next = offset.checked_add(8)?;
                if next > data.len() {
                    return None;
                }
                offset = next;
            }
            _ => return None,
        }
    }

    let scale = if let Some(factor) = window_scaling_factor {
        if factor <= 0 {
            return None;
        }
        if let Some(dpi) = unscaled_dpi
            && dpi > 0
        {
            (factor as f32) * (dpi as f32 / 1024.0 / 96.0)
        } else {
            factor as f32
        }
    } else if let Some(dpi) = xft_dpi
        && dpi > 0
    {
        (dpi as f32 / 1024.0) / 96.0
    } else {
        return None;
    };

    (scale.is_sign_positive() && scale.is_normal()).then_some(scale)
}

/// Pure priority resolver matching `get_scale_factor`:
/// `GPUI_X11_SCALE_FACTOR` -> XSettings -> `Xft.dpi` -> RandR -> `1.0`.
#[cfg(test)]
pub(crate) fn resolve_scale_factor(
    env_scale: Option<f32>,
    xsettings_scale: Option<f32>,
    xft_dpi: Option<f32>,
    randr_scale: Option<f32>,
) -> f32 {
    let valid = |s: f32| s.is_sign_positive() && s.is_normal();
    if let Some(s) = env_scale.filter(|&s| valid(s)) {
        return s;
    }
    if let Some(s) = xsettings_scale.filter(|&s| valid(s)) {
        return s;
    }
    if let Some(dpi) = xft_dpi {
        let s = dpi / 96.0;
        if valid(s) {
            return s;
        }
    }
    if let Some(s) = randr_scale.filter(|&s| valid(s)) {
        return s;
    }
    1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    enum TestVal<'a> {
        Int(i32),
        Str(&'a str),
        Color(u16, u16, u16, u16),
    }

    fn build_xsettings_blob(endian: Endian, entries: &[(&str, TestVal<'_>)]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.push(match endian {
            Endian::Little => b'l',
            Endian::Big => b'B',
        });
        buf.extend_from_slice(&[0, 0, 0]); // pad
        let push_u16 = |b: &mut Vec<u8>, v: u16| match endian {
            Endian::Little => b.extend_from_slice(&v.to_le_bytes()),
            Endian::Big => b.extend_from_slice(&v.to_be_bytes()),
        };
        let push_u32 = |b: &mut Vec<u8>, v: u32| match endian {
            Endian::Little => b.extend_from_slice(&v.to_le_bytes()),
            Endian::Big => b.extend_from_slice(&v.to_be_bytes()),
        };
        let push_i32 = |b: &mut Vec<u8>, v: i32| match endian {
            Endian::Little => b.extend_from_slice(&v.to_le_bytes()),
            Endian::Big => b.extend_from_slice(&v.to_be_bytes()),
        };
        push_u32(&mut buf, 1); // serial
        push_u32(&mut buf, entries.len() as u32);
        for (name, val) in entries {
            let tag = match val {
                TestVal::Int(_) => XSETTINGS_TYPE_INTEGER,
                TestVal::Str(_) => XSETTINGS_TYPE_STRING,
                TestVal::Color(..) => XSETTINGS_TYPE_COLOR,
            };
            buf.push(tag);
            buf.push(0); // pad
            push_u16(&mut buf, name.len() as u16);
            buf.extend_from_slice(name.as_bytes());
            while buf.len() % 4 != 0 {
                buf.push(0);
            }
            push_u32(&mut buf, 0); // last-change-serial
            match val {
                TestVal::Int(v) => push_i32(&mut buf, *v),
                TestVal::Str(s) => {
                    push_u32(&mut buf, s.len() as u32);
                    buf.extend_from_slice(s.as_bytes());
                    while buf.len() % 4 != 0 {
                        buf.push(0);
                    }
                }
                TestVal::Color(r, g, b, a) => {
                    push_u16(&mut buf, *r);
                    push_u16(&mut buf, *g);
                    push_u16(&mut buf, *b);
                    push_u16(&mut buf, *a);
                }
            }
        }
        buf
    }

    /// T06 (R2): LE `Gdk/WindowScalingFactor` alone (1, 2, 3).
    #[test]
    fn t06_le_gdk_window_scaling_factor_alone() {
        for factor in [1, 2, 3] {
            let blob = build_xsettings_blob(
                Endian::Little,
                &[("Gdk/WindowScalingFactor", TestVal::Int(factor))],
            );
            assert_eq!(parse_xsettings_scale_factor(&blob), Some(factor as f32));
        }
    }

    /// T07 (R2): LE `Gdk/WindowScalingFactor` + `Gdk/UnscaledDPI` (150%, 200%, 125%).
    #[test]
    fn t07_le_gdk_window_scaling_factor_with_unscaled_dpi() {
        let cases = [
            (2, 73_728, 1.5f32),  // 2 * (72 * 1024 / 1024 / 96) = 1.5
            (2, 98_304, 2.0f32),  // 2 * (96 * 1024 / 1024 / 96) = 2.0
            (1, 122_880, 1.25f32), // 1 * (120 * 1024 / 1024 / 96) = 1.25
        ];
        for (factor, dpi, expected) in cases {
            let blob = build_xsettings_blob(
                Endian::Little,
                &[
                    ("Gdk/WindowScalingFactor", TestVal::Int(factor)),
                    ("Gdk/UnscaledDPI", TestVal::Int(dpi)),
                ],
            );
            let got = parse_xsettings_scale_factor(&blob).expect("valid fractional scale");
            assert!((got - expected).abs() < 1e-5, "got {got}, expected {expected}");
        }
    }

    /// T08 (R2): LE `Xft/DPI` fallback when `Gdk/WindowScalingFactor` is absent (200%, 150%, -1).
    #[test]
    fn t08_le_xft_dpi_fallback_and_unset_sentinel() {
        let b200 = build_xsettings_blob(Endian::Little, &[("Xft/DPI", TestVal::Int(196_608))]);
        assert_eq!(parse_xsettings_scale_factor(&b200), Some(2.0));

        let b150 = build_xsettings_blob(Endian::Little, &[("Xft/DPI", TestVal::Int(147_456))]);
        assert_eq!(parse_xsettings_scale_factor(&b150), Some(1.5));

        let bunset = build_xsettings_blob(Endian::Little, &[("Xft/DPI", TestVal::Int(-1))]);
        assert_eq!(parse_xsettings_scale_factor(&bunset), None);
    }

    /// T09 (R3): Big-endian (`b'B'`) blob with `Gdk/WindowScalingFactor` + `Gdk/UnscaledDPI`.
    #[test]
    fn t09_big_endian_xsettings_blob() {
        let blob = build_xsettings_blob(
            Endian::Big,
            &[
                ("Gdk/WindowScalingFactor", TestVal::Int(2)),
                ("Gdk/UnscaledDPI", TestVal::Int(98_304)),
            ],
        );
        assert_eq!(parse_xsettings_scale_factor(&blob), Some(2.0));
    }

    /// T10 (R3): Preceding String (len % 4 = 0,1,2,3), Color, and unrelated Integer records before target.
    #[test]
    fn t10_padding_and_mixed_value_types_before_target() {
        let blob = build_xsettings_blob(
            Endian::Little,
            &[
                ("Net/Theme0", TestVal::Str("abcd")), // len % 4 == 0
                ("Net/Theme1", TestVal::Str("a")),    // len % 4 == 1
                ("Net/Theme2", TestVal::Str("ab")),   // len % 4 == 2
                ("Net/Theme3", TestVal::Str("abc")),  // len % 4 == 3
                ("Net/BgColor", TestVal::Color(0xffff, 0x8000, 0x0000, 0xffff)),
                ("Gtk/CursorBlink", TestVal::Int(1)),
                ("Gdk/WindowScalingFactor", TestVal::Int(2)),
            ],
        );
        assert_eq!(parse_xsettings_scale_factor(&blob), Some(2.0));
    }

    /// T11 (R4): Non-positive `Gdk/WindowScalingFactor` (0, -2) returns `None`.
    #[test]
    fn t11_invalid_scaling_factor_returns_none() {
        for bad in [0, -2] {
            let blob = build_xsettings_blob(
                Endian::Little,
                &[("Gdk/WindowScalingFactor", TestVal::Int(bad))],
            );
            assert_eq!(parse_xsettings_scale_factor(&blob), None);
        }
    }

    /// T12 (R5): Malformed / truncated / excessive-count blobs return `None` without panicking.
    #[test]
    fn t12_malformed_and_truncated_blobs_return_none() {
        assert_eq!(parse_xsettings_scale_factor(&[]), None);
        assert_eq!(parse_xsettings_scale_factor(&[b'l'; 11]), None);
        // Unknown byte order
        assert_eq!(parse_xsettings_scale_factor(&[0x00; 16]), None);
        // Excessive n_settings = u32::MAX in 12-byte header
        let mut huge = vec![b'l', 0, 0, 0, 1, 0, 0, 0];
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse_xsettings_scale_factor(&huge), None);
        // Truncated String / Color / Integer records
        let valid_str = build_xsettings_blob(Endian::Little, &[("A", TestVal::Str("hello"))]);
        assert_eq!(parse_xsettings_scale_factor(&valid_str[..valid_str.len() - 2]), None);
        let valid_col = build_xsettings_blob(Endian::Little, &[("C", TestVal::Color(1, 2, 3, 4))]);
        assert_eq!(parse_xsettings_scale_factor(&valid_col[..valid_col.len() - 3]), None);
        let valid_int = build_xsettings_blob(Endian::Little, &[("I", TestVal::Int(2))]);
        assert_eq!(parse_xsettings_scale_factor(&valid_int[..valid_int.len() - 1]), None);
        // Unknown type tag 99
        let mut bad_type = build_xsettings_blob(Endian::Little, &[("X", TestVal::Int(2))]);
        bad_type[12] = 99;
        assert_eq!(parse_xsettings_scale_factor(&bad_type), None);
    }

    /// T13 (R4): Fallback priority order: env -> XSettings -> Xft.dpi -> RandR -> 1.0.
    #[test]
    fn t13_scale_factor_priority_resolution() {
        assert_eq!(resolve_scale_factor(Some(1.75), Some(2.0), Some(96.0), Some(1.0)), 1.75);
        assert_eq!(resolve_scale_factor(None, Some(2.0), Some(96.0), Some(1.0)), 2.0);
        assert_eq!(resolve_scale_factor(None, None, Some(144.0), Some(1.0)), 1.5);
        assert_eq!(resolve_scale_factor(None, None, None, Some(1.25)), 1.25);
        assert_eq!(resolve_scale_factor(None, None, None, None), 1.0);
    }
}
