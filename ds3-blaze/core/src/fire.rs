//! Blaze 3 ("Fire") frame codec.
//!
//! Frame header, big endian:
//! `length:u16 component:u16 command:u16 error:u16 type<<4:u8 options<<4:u8 seq:u16`,
//! followed by `length_hi:u16` when [`OPT_JUMBO_FRAME`] is set.

use crate::components;
use bytes::{Buf, BufMut, Bytes, BytesMut};
use std::fmt;
use std::io;
use tdf::{TdfDeserializer, TdfSerialize, TdfStringifier, serialize_vec};
use tokio_util::codec::{Decoder, Encoder};

/// Option bit that extends the frame length to 32 bits.
pub const OPT_JUMBO_FRAME: u8 = 0x1;

const HEADER_SIZE: usize = 12;
const JUMBO_SIZE: usize = 2;

/// Largest frame body the decoder accepts, in bytes.
// Frames from the game and from EA's server stay within a few kilobytes. The cap
// stops a 32-bit jumbo length from making the decoder buffer up to 4 GiB.
pub const MAX_FRAME_LEN: usize = 1 << 20;

/// Frame direction and kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameType {
    Request,
    Response,
    Notify,
    Error,
    /// A value outside the four known kinds, kept verbatim for logging.
    Other(u8),
}

impl FrameType {
    fn from_bits(value: u8) -> Self {
        match value {
            0 => Self::Request,
            1 => Self::Response,
            2 => Self::Notify,
            3 => Self::Error,
            other => Self::Other(other),
        }
    }

    fn bits(self) -> u8 {
        match self {
            Self::Request => 0,
            Self::Response => 1,
            Self::Notify => 2,
            Self::Error => 3,
            Self::Other(value) => value,
        }
    }
}

/// Decoded frame header.
#[derive(Debug, Clone)]
pub struct FrameHeader {
    pub component: u16,
    pub command: u16,
    pub error: u16,
    pub ty: FrameType,
    pub options: u8,
    pub seq: u16,
}

/// A frame header with its TDF-encoded body.
pub struct Frame {
    pub header: FrameHeader,
    pub contents: Bytes,
}

impl Frame {
    /// Returns a request frame carrying `value` as its body.
    pub fn request<V: TdfSerialize>(seq: u16, component: u16, command: u16, value: V) -> Frame {
        Frame {
            header: FrameHeader {
                component,
                command,
                error: 0,
                ty: FrameType::Request,
                options: 0,
                seq,
            },
            contents: Bytes::from(serialize_vec(&value)),
        }
    }

    /// Returns a response to `request` carrying `value` as its body.
    pub fn response<V: TdfSerialize>(request: &FrameHeader, value: V) -> Frame {
        Self::response_raw(request, Bytes::from(serialize_vec(&value)))
    }

    /// Returns a response to `request` with an empty body.
    pub fn response_empty(request: &FrameHeader) -> Frame {
        Self::response_raw(request, Bytes::new())
    }

    /// Returns an error reply to `request` with error code `code` and an empty body.
    pub fn error(request: &FrameHeader, code: u16) -> Frame {
        let mut frame = Self::response_raw(request, Bytes::new());
        frame.header.ty = FrameType::Error;
        frame.header.error = code;
        frame
    }

    /// Returns a notification frame carrying `value` as its body.
    pub fn notify<V: TdfSerialize>(component: u16, command: u16, value: V) -> Frame {
        Frame {
            header: FrameHeader {
                component,
                command,
                error: 0,
                ty: FrameType::Notify,
                options: 0,
                seq: 0,
            },
            contents: Bytes::from(serialize_vec(&value)),
        }
    }

    fn response_raw(request: &FrameHeader, contents: Bytes) -> Frame {
        Frame {
            header: FrameHeader {
                component: request.component,
                command: request.command,
                error: 0,
                ty: FrameType::Response,
                options: 0,
                seq: request.seq,
            },
            contents,
        }
    }
}

/// Commands whose request bodies carry credentials and are left out of logs.
// Whole bodies rather than HIDDEN_TAGS: which tags hold a credential differs
// between login commands and client versions, and a tag missing from a list
// would put a live EA token in the log. Hiding the body needs no such list and
// holds when the body does not parse.
const HIDDEN_BODIES: &[(u16, u16)] = &[
    (
        components::authentication::COMPONENT,
        components::authentication::ORIGIN_LOGIN,
    ),
    (
        components::authentication::COMPONENT,
        components::authentication::SILENT_LOGIN,
    ),
    (
        components::authentication::COMPONENT,
        components::authentication::LOGIN,
    ),
];

/// Tags whose values are replaced by [`HIDDEN_VALUE`] wherever they appear in a
/// logged body.
const HIDDEN_TAGS: &[&str] = &[
    // preAuth: hardware identifiers of the client PC.
    "HWID", "MAC",
    // setUsersToList: persona names and EA ids of the player's EA App friends.
    "PNAM", "XREF", // setClientMetrics: the UPnP name of the player's router.
    "UDEV",
];

/// Placeholder written in place of a [`HIDDEN_TAGS`] value.
const HIDDEN_VALUE: &str = "<hidden>";

/// Requests that carry [`HIDDEN_TAGS`] values; their bodies are left out of
/// logs when they do not parse as TDF.
// The hex dump written for an unparsed body would show those values verbatim.
const PERSONAL_BODIES: &[(u16, u16)] = &[
    (components::util::COMPONENT, components::util::PRE_AUTH),
    (
        components::util::COMPONENT,
        components::util::SET_CLIENT_METRICS,
    ),
    (
        components::association_lists::COMPONENT,
        components::association_lists::SET_USERS_TO_LIST,
    ),
];

/// Returns `tree` with the value of every [`HIDDEN_TAGS`] field replaced by
/// [`HIDDEN_VALUE`].
///
/// Returns `None` when such a field holds anything other than a number or a
/// string on a single line.
fn mask_tree(tree: &str) -> Option<String> {
    let mut out = String::with_capacity(tree.len());
    for line in tree.split_inclusive('\n') {
        let body = line.trim_end_matches('\n');
        let indent = body.len() - body.trim_start_matches(' ').len();
        let field = &body[indent..];
        let hidden = HIDDEN_TAGS.iter().find_map(|tag| {
            field
                .strip_prefix('"')
                .and_then(|rest| rest.strip_prefix(tag))
                .and_then(|rest| rest.strip_prefix("\": "))
                .map(|value| (tag, value))
        });
        let Some((tag, value)) = hidden else {
            out.push_str(line);
            continue;
        };
        // The stringifier writes strings without escaping, so a quote or a line
        // break inside one would let part of the value pass as other lines.
        let value = value.strip_suffix(',')?;
        let single_string = value.len() >= 2
            && value.starts_with('"')
            && value.ends_with('"')
            && !value[1..value.len() - 1].contains('"');
        let number = !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
        if !single_string && !number {
            return None;
        }
        out.push_str(&body[..indent]);
        out.push_str(&format!("\"{tag}\": {HIDDEN_VALUE},"));
        out.push_str(&line[body.len()..]);
    }
    Some(out)
}

impl fmt::Display for Frame {
    /// Formats the header on one line, then the body as a TDF tree, or as hex
    /// when the body does not parse as TDF.
    ///
    /// Request bodies of [`HIDDEN_BODIES`] commands are replaced by a
    /// placeholder, and so are bodies whose [`HIDDEN_TAGS`] values cannot be
    /// masked, or that belong to [`PERSONAL_BODIES`] requests and do not parse.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let h = &self.header;
        let notify = h.ty == FrameType::Notify;
        writeln!(
            f,
            "{:?} seq={} {}->{} ({:#06x}->{:#06x}) error={:#06x} options={:#x} len={}",
            h.ty,
            h.seq,
            components::component_name(h.component).unwrap_or("?"),
            components::command_name(h.component, h.command, notify).unwrap_or("?"),
            h.component,
            h.command,
            h.error,
            h.options,
            self.contents.len()
        )?;
        if self.contents.is_empty() {
            return Ok(());
        }
        if h.ty == FrameType::Request && HIDDEN_BODIES.contains(&(h.component, h.command)) {
            return writeln!(f, "(body hidden: credentials)");
        }
        let (tree, complete) =
            TdfStringifier::<String>::new_string(TdfDeserializer::new(&self.contents));
        let personal =
            h.ty == FrameType::Request && PERSONAL_BODIES.contains(&(h.component, h.command));
        match mask_tree(&tree) {
            Some(masked) if complete || !personal => {
                f.write_str(&masked)?;
                if !complete {
                    writeln!(f, "\n(TDF parse stopped) raw: {}", hex(&self.contents))?;
                }
                Ok(())
            }
            _ => writeln!(f, "(body hidden: personal data)"),
        }
    }
}

/// Returns `data` as lowercase hex with a space between bytes.
pub fn hex(data: &[u8]) -> String {
    data.iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Stateful decoder and encoder for [`Frame`].
#[derive(Default)]
pub struct FireCodec {
    pending: Option<(FrameHeader, usize, bool)>,
}

impl Decoder for FireCodec {
    type Item = Frame;
    type Error = io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Frame>, io::Error> {
        if self.pending.is_none() {
            if src.len() < HEADER_SIZE {
                return Ok(None);
            }
            let length = src.get_u16() as usize;
            let header = FrameHeader {
                component: src.get_u16(),
                command: src.get_u16(),
                error: src.get_u16(),
                ty: FrameType::from_bits(src.get_u8() >> 4),
                options: src.get_u8() >> 4,
                seq: src.get_u16(),
            };
            let jumbo = header.options & OPT_JUMBO_FRAME != 0;
            self.pending = Some((header, length, jumbo));
        }

        let (_, length, jumbo) = self.pending.as_mut().expect("pending header");
        if *jumbo {
            if src.len() < JUMBO_SIZE {
                return Ok(None);
            }
            *length |= (src.get_u16() as usize) << 16;
            *jumbo = false;
        }
        if *length > MAX_FRAME_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("frame body of {length} bytes exceeds {MAX_FRAME_LEN}"),
            ));
        }
        if src.len() < *length {
            return Ok(None);
        }

        let (header, length, _) = self.pending.take().expect("pending header");
        let contents = src.split_to(length).freeze();
        Ok(Some(Frame { header, contents }))
    }
}

impl Encoder<Frame> for FireCodec {
    type Error = io::Error;

    fn encode(&mut self, frame: Frame, dst: &mut BytesMut) -> Result<(), io::Error> {
        let h = &frame.header;
        let length = frame.contents.len();
        let mut options = h.options;
        if length > u16::MAX as usize {
            options |= OPT_JUMBO_FRAME;
        }
        dst.put_u16(length as u16);
        dst.put_u16(h.component);
        dst.put_u16(h.command);
        dst.put_u16(h.error);
        dst.put_u8(h.ty.bits() << 4);
        dst.put_u8(options << 4);
        dst.put_u16(h.seq);
        if options & OPT_JUMBO_FRAME != 0 {
            dst.put_u16((length >> 16) as u16);
        }
        dst.extend_from_slice(&frame.contents);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(len: usize) -> Frame {
        Frame {
            header: FrameHeader {
                component: 9,
                command: 2,
                error: 0,
                ty: FrameType::Request,
                options: 0,
                seq: 1,
            },
            contents: Bytes::from(vec![0xab; len]),
        }
    }

    fn encoded(frame: Frame) -> BytesMut {
        let mut buf = BytesMut::new();
        FireCodec::default()
            .encode(frame, &mut buf)
            .expect("encode");
        buf
    }

    /// A `setUsersToList` request listing one friend named `name`.
    struct Friends<'a> {
        name: &'a str,
    }

    impl TdfSerialize for Friends<'_> {
        fn serialize<S: tdf::TdfSerializer>(&self, w: &mut S) {
            w.tag_list_start(b"BIDL", tdf::TdfType::Group, 1);
            w.tag_str(b"PNAM", self.name);
            w.tag_u64(b"XREF", 1_000_000_000_042);
            w.tag_group_end();
            w.tag_u8(b"MUTA", 0);
        }
    }

    fn friends_request(name: &str) -> Frame {
        Frame::request(
            1,
            components::association_lists::COMPONENT,
            components::association_lists::SET_USERS_TO_LIST,
            Friends { name },
        )
    }

    #[test]
    fn friend_names_and_ids_are_masked() {
        let text = friends_request("SomeFriend").to_string();
        assert!(!text.contains("SomeFriend"), "{text}");
        assert!(!text.contains("1000000000042"), "{text}");
        assert!(text.contains("\"PNAM\": <hidden>,"), "{text}");
        assert!(text.contains("\"XREF\": <hidden>,"), "{text}");
        assert!(text.contains("\"MUTA\": 0,"), "{text}");
    }

    #[test]
    fn value_spanning_lines_hides_the_whole_body() {
        let text = friends_request("a\n      \"MUTA\": 1,\n\"").to_string();
        assert!(text.ends_with("(body hidden: personal data)\n"), "{text}");
        assert!(!text.contains("MUTA"), "{text}");
    }

    #[test]
    fn value_with_a_quote_hides_the_whole_body() {
        let text = friends_request("a\", \"b").to_string();
        assert!(text.ends_with("(body hidden: personal data)\n"), "{text}");
    }

    #[test]
    fn unparsed_personal_body_is_not_dumped() {
        let mut frame = friends_request("SomeFriend");
        let mut contents = frame.contents.to_vec();
        contents.truncate(contents.len() - 4);
        frame.contents = Bytes::from(contents);
        let text = frame.to_string();
        assert!(text.ends_with("(body hidden: personal data)\n"), "{text}");
        assert!(!text.contains("raw:"), "{text}");
    }

    #[test]
    fn unparsed_body_of_other_commands_is_dumped() {
        let text = frame(3).to_string();
        assert!(text.contains("(TDF parse stopped) raw: ab ab ab"), "{text}");
    }

    #[test]
    fn jumbo_frame_within_the_limit_round_trips() {
        let mut buf = encoded(frame(70_000));
        let decoded = FireCodec::default().decode(&mut buf).expect("decode");
        assert_eq!(decoded.expect("frame").contents.len(), 70_000);
        assert!(buf.is_empty());
    }

    #[test]
    fn partial_frame_waits_for_the_rest() {
        let mut whole = encoded(frame(100));
        let mut buf = whole.split_to(HEADER_SIZE + 50);
        let mut codec = FireCodec::default();
        assert!(codec.decode(&mut buf).expect("decode").is_none());
        buf.extend_from_slice(&whole);
        assert_eq!(
            codec
                .decode(&mut buf)
                .expect("decode")
                .expect("frame")
                .contents
                .len(),
            100
        );
    }

    #[test]
    fn header_announcing_an_oversized_body_is_refused() {
        // Only the header arrives: the length alone decides, before any body is buffered.
        let mut buf = encoded(frame(MAX_FRAME_LEN + 1)).split_to(HEADER_SIZE + JUMBO_SIZE);
        let Err(err) = FireCodec::default().decode(&mut buf) else {
            panic!("oversized frame accepted");
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
