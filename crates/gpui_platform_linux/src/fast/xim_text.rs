//! Text from X11 input methods (XIM) that `zed-xim`, the client library, loses.
//!
//! Input methods send text as compound text: runs of bytes, each in the
//! character set that escape sequences before it select. The library decodes
//! each run by the one sequence right before it, which loses text in two ways.
//! It does not know `ESC ( B`, back to ASCII, and takes it for text, so "あAbc"
//! from IBus and Mozc arrives as "あ(BAbc". And it does not remember the
//! character sets selected earlier, so what follows `ESC % @`, the end of a run
//! in UTF-8, is dropped, and "việt" arrives as "việ".
//!
//! The library reads a message and decodes it in one call, so the only place
//! to step in is the connection it reads from: [`XimConnection`] is the X
//! connection with the text in its replies rewritten so that the library decodes
//! all of it.
//!
//! This can go once GPUI depends on a client library whose decoder remembers
//! the character sets. zed-industries/xim-rs#2 and zed-industries/xim-rs#5 are
//! open for parts of it.

use std::{io::IoSlice, mem, rc::Rc};

use x11rb::{
    connection::{
        BufWithFds, Connection, DiscardMode, RawEventAndSeqNumber, ReplyOrError, RequestConnection,
        RequestKind, SequenceNumber,
    },
    cookie::{Cookie, CookieWithFds, VoidCookie},
    errors::{ConnectionError, ParseError, ReplyOrIdError},
    protocol::{Event, xproto::Setup},
    utils::RawFdContainer,
    x11_utils::{ExtensionInformation, TryParse, TryParseFd, X11Error},
    xcb_ffi::XCBConnection,
};
use xim::{
    CommitData, Request, XimWrite as _,
    x11rb::{HasConnection, X11rbClient},
};

type XcbBuf = <XCBConnection as RequestConnection>::Buf;

/// The XIM client, reading from an [`XimConnection`].
pub(crate) type XimClient = X11rbClient<XimConnection>;

/// The X connection as the XIM client sees it.
pub(crate) struct XimConnection(Rc<XCBConnection>);

impl XimConnection {
    pub(crate) fn new(connection: &Rc<XCBConnection>) -> Self {
        Self(connection.clone())
    }
}

impl HasConnection for XimConnection {
    type Connection = Self;

    fn conn(&self) -> &Self {
        self
    }
}

/// What the X server sent, or a reply rewritten by [`rewrite_reply`].
#[derive(Debug)]
pub(crate) enum XimBuf {
    Received(XcbBuf),
    Rewritten(Vec<u8>),
}

impl AsRef<[u8]> for XimBuf {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Received(bytes) => bytes.as_ref(),
            Self::Rewritten(bytes) => bytes,
        }
    }
}

/// Forwards to the X connection, except that the replies the library waits for
/// go through [`rewrite_reply`]. A forwarded cookie is forgotten because dropping it would
/// discard the reply the returned cookie is for.
impl RequestConnection for XimConnection {
    type Buf = XimBuf;

    fn send_request_with_reply<R: TryParse>(
        &self,
        bufs: &[IoSlice<'_>],
        fds: Vec<RawFdContainer>,
    ) -> Result<Cookie<'_, Self, R>, ConnectionError> {
        let cookie = self.0.send_request_with_reply::<R>(bufs, fds)?;
        let sequence = cookie.sequence_number();
        mem::forget(cookie);
        Ok(Cookie::new(self, sequence))
    }

    fn send_request_with_reply_with_fds<R: TryParseFd>(
        &self,
        bufs: &[IoSlice<'_>],
        fds: Vec<RawFdContainer>,
    ) -> Result<CookieWithFds<'_, Self, R>, ConnectionError> {
        let cookie = self.0.send_request_with_reply_with_fds::<R>(bufs, fds)?;
        let sequence = cookie.sequence_number();
        mem::forget(cookie);
        Ok(CookieWithFds::new(self, sequence))
    }

    fn send_request_without_reply(
        &self,
        bufs: &[IoSlice<'_>],
        fds: Vec<RawFdContainer>,
    ) -> Result<VoidCookie<'_, Self>, ConnectionError> {
        let cookie = self.0.send_request_without_reply(bufs, fds)?;
        let sequence = cookie.sequence_number();
        mem::forget(cookie);
        Ok(VoidCookie::new(self, sequence))
    }

    fn discard_reply(&self, sequence: SequenceNumber, kind: RequestKind, mode: DiscardMode) {
        self.0.discard_reply(sequence, kind, mode)
    }

    fn prefetch_extension_information(&self, name: &'static str) -> Result<(), ConnectionError> {
        self.0.prefetch_extension_information(name)
    }

    fn extension_information(
        &self,
        name: &'static str,
    ) -> Result<Option<ExtensionInformation>, ConnectionError> {
        self.0.extension_information(name)
    }

    fn wait_for_reply_or_raw_error(
        &self,
        sequence: SequenceNumber,
    ) -> Result<ReplyOrError<XimBuf>, ConnectionError> {
        Ok(match self.0.wait_for_reply_or_raw_error(sequence)? {
            ReplyOrError::Reply(reply) => ReplyOrError::Reply(match rewrite_reply(&reply) {
                Some(rewritten) => XimBuf::Rewritten(rewritten),
                None => XimBuf::Received(reply),
            }),
            ReplyOrError::Error(error) => ReplyOrError::Error(XimBuf::Received(error)),
        })
    }

    fn wait_for_reply(&self, sequence: SequenceNumber) -> Result<Option<XimBuf>, ConnectionError> {
        Ok(self.0.wait_for_reply(sequence)?.map(XimBuf::Received))
    }

    fn wait_for_reply_with_fds_raw(
        &self,
        sequence: SequenceNumber,
    ) -> Result<ReplyOrError<BufWithFds<XimBuf>, XimBuf>, ConnectionError> {
        Ok(match self.0.wait_for_reply_with_fds_raw(sequence)? {
            ReplyOrError::Reply((reply, fds)) => {
                ReplyOrError::Reply((XimBuf::Received(reply), fds))
            }
            ReplyOrError::Error(error) => ReplyOrError::Error(XimBuf::Received(error)),
        })
    }

    fn check_for_raw_error(
        &self,
        sequence: SequenceNumber,
    ) -> Result<Option<XimBuf>, ConnectionError> {
        Ok(self.0.check_for_raw_error(sequence)?.map(XimBuf::Received))
    }

    fn prefetch_maximum_request_bytes(&self) {
        self.0.prefetch_maximum_request_bytes()
    }

    fn maximum_request_bytes(&self) -> usize {
        self.0.maximum_request_bytes()
    }

    fn parse_error(&self, error: &[u8]) -> Result<X11Error, ParseError> {
        self.0.parse_error(error)
    }

    fn parse_event(&self, event: &[u8]) -> Result<Event, ParseError> {
        self.0.parse_event(event)
    }
}

impl Connection for XimConnection {
    fn wait_for_raw_event_with_sequence(
        &self,
    ) -> Result<RawEventAndSeqNumber<XimBuf>, ConnectionError> {
        let (event, sequence) = self.0.wait_for_raw_event_with_sequence()?;
        Ok((XimBuf::Received(event), sequence))
    }

    fn poll_for_raw_event_with_sequence(
        &self,
    ) -> Result<Option<RawEventAndSeqNumber<XimBuf>>, ConnectionError> {
        let event = self.0.poll_for_raw_event_with_sequence()?;
        Ok(event.map(|(event, sequence)| (XimBuf::Received(event), sequence)))
    }

    fn flush(&self) -> Result<(), ConnectionError> {
        self.0.flush()
    }

    fn setup(&self) -> &Setup {
        self.0.setup()
    }

    fn generate_id(&self) -> Result<u32, ReplyOrIdError> {
        self.0.generate_id()
    }
}

/// Rewrites the reply to the `GetProperty` request that reads an XIM message,
/// or returns `None` to leave it as it is.
///
/// A message of up to 20 bytes comes in an event instead and is not rewritten.
/// That leaves 8 bytes for text, too few for either sequence the library gets
/// wrong. Only a Latin-1 letter right after a single CJK character, "漢é", is
/// still lost there.
fn rewrite_reply(reply: &[u8]) -> Option<Vec<u8>> {
    /// `GetProperty` replies hold the value's length here, and the value after
    /// a header of 32 bytes.
    const VALUE_LENGTH: std::ops::Range<usize> = 16..20;
    const HEADER: usize = 32;

    let value = reply.get(HEADER..)?;
    if !may_need_rewriting(message_text(value)?) {
        return None;
    }
    let length = u32::from_ne_bytes(reply[VALUE_LENGTH].try_into().ok()?) as usize;
    let message = rewrite_message(value.get(..length)?)?;
    let mut rewritten = reply[..HEADER].to_vec();
    // XIM messages are padded to 4 bytes, the unit of a reply's length.
    rewritten[4..8].copy_from_slice(&(message.len() as u32 / 4).to_ne_bytes());
    rewritten[VALUE_LENGTH].copy_from_slice(&(message.len() as u32).to_ne_bytes());
    rewritten.extend_from_slice(&message);
    Some(rewritten)
}

/// The text in an XIM message, or `None` for a message without text. Found
/// without parsing the message, which every message would pay for.
fn message_text(message: &[u8]) -> Option<&[u8]> {
    let u16_at = |at: usize| {
        Some(u16::from_ne_bytes(
            message.get(at..at + 2)?.try_into().ok()?,
        ))
    };
    let text = match message.first()? {
        // XIM_COMMIT, whose flag tells that it holds text and no key symbol.
        63 if matches!(u16_at(8)?, 2 | 3) => 12,
        // XIM_PREEDIT_DRAW
        75 => 26,
        _ => return None,
    };
    message.get(text..text + u16_at(text - 2)? as usize)
}

/// Whether [`rewrite_compound_text`] might change `text`. A conversion to kana
/// and kanji has ASCII bytes and none of these escape sequences.
fn may_need_rewriting(text: &[u8]) -> bool {
    text.contains(&0x1b)
        && (!text.is_ascii()
            // Not `any`: without the early exit this compiles to SIMD.
            || text.iter().zip(&text[1..]).fold(false, |found, (a, b)| {
                found | ((*a == 0x1b) & ((*b == b'(') | (*b == b'%')))
            }))
}

/// Rewrites the text in an XIM message, or returns `None` if the client
/// library decodes the message correctly as it is.
fn rewrite_message(message: &[u8]) -> Option<Vec<u8>> {
    let mut request: Request = xim::read(message).ok()?;
    let text = match &mut request {
        Request::Commit {
            data: CommitData::Chars { commited, .. },
            ..
        } => commited,
        Request::PreeditDraw { preedit_string, .. } => preedit_string,
        _ => return None,
    };
    // The message holds the length of its text in 16 bits.
    *text = rewrite_compound_text(text).filter(|text| text.len() <= u16::MAX as usize)?;
    let mut rewritten = vec![0; request.size()];
    xim::write(&request, &mut rewritten);
    Some(rewritten)
}

/// Gives every run in `text` an escape sequence of its own that the client
/// library knows, or returns `None` if `text` is like that already.
///
/// Compound text has two character sets at a time, one for bytes below 0x80
/// and one for the rest, and both stay in use across the escape sequences that
/// change something else. The library takes a sequence for the character set of
/// all bytes up to the next one.
fn rewrite_compound_text(text: &[u8]) -> Option<Vec<u8>> {
    // `None` is ASCII, which every set for the high bytes also decodes.
    let mut low: Option<&[u8]> = None;
    // Latin-1.
    let mut high: &[u8] = b"-A";

    let mut segments = text.split(|byte| *byte == 0x1b);
    let mut rewritten = segments.next()?.to_vec();
    let mut push = |escape: &[u8], run: &[u8]| {
        rewritten.push(0x1b);
        rewritten.extend_from_slice(escape);
        rewritten.extend_from_slice(run);
    };
    for segment in segments {
        let run = match segment {
            [b'(', b'B' | b'J', run @ ..] => {
                low = None;
                run
            }
            [b'$', b'(', _, run @ ..] => {
                low = Some(&segment[..3]);
                run
            }
            [b'-', _, run @ ..] => {
                high = &segment[..2];
                run
            }
            // The end of a run in UTF-8.
            [b'%', b'@', run @ ..] => {
                push(b"%@", b"");
                run
            }
            _ => {
                push(segment, b"");
                continue;
            }
        };
        match low {
            None if run.is_empty() => {}
            None => push(high, run),
            Some(low) => {
                for run in run.chunk_by(|a, b| a.is_ascii() == b.is_ascii()) {
                    push(if run[0].is_ascii() { low } else { high }, run);
                }
            }
        }
    }
    (rewritten != text).then_some(rewritten)
}

#[cfg(test)]
mod tests {
    use super::{
        may_need_rewriting, message_text, rewrite_compound_text, rewrite_message, rewrite_reply,
    };
    use x11rb::{protocol::xproto::GetPropertyReply, x11_utils::TryParse as _};
    use xim::{CommitData, Feedback, PreeditDrawStatus, Request, XimWrite as _};

    /// Compound text libX11 makes for the text in the comment, and what the
    /// client library has to be given to decode it.
    #[test]
    fn text_after_another_character_set_is_kept() {
        for (text, expected) in [
            // あ1
            (&b"\x1b$(B$\"\x1b(B1"[..], &b"\x1b$(B$\"\x1b-A1"[..]),
            // 漢1
            (b"\x1b$(B4A\x1b(B1", b"\x1b$(B4A\x1b-A1"),
            // 买入 100 股
            (
                b"\x1b$(ABr\x1b$(BF~\x1b(B 100 \x1b$(B8T",
                b"\x1b$(ABr\x1b$(BF~\x1b-A 100 \x1b$(B8T",
            ),
            // あ(B
            (b"\x1b$(B$\"\x1b(B(B", b"\x1b$(B$\"\x1b-A(B"),
            // việt
            (
                b"vi\x1b%G\xe1\xbb\x87\x1b%@t",
                b"vi\x1b%G\xe1\xbb\x87\x1b%@\x1b-At",
            ),
            // 漢ế漢
            (
                b"\x1b$(B4A\x1b%G\xe1\xba\xbf\x1b%@4A",
                b"\x1b$(B4A\x1b%G\xe1\xba\xbf\x1b%@\x1b$(B4A",
            ),
            // 漢é1
            (b"\x1b$(B4A\xe9\x1b(B1", b"\x1b$(B4A\x1b-A\xe9\x1b-A1"),
            // 漢ą漢1ą
            (
                b"\x1b$(B4A\x1b-B\xb14A\x1b(B1\xb1",
                b"\x1b$(B4A\x1b-B\xb1\x1b$(B4A\x1b-B1\xb1",
            ),
            // 你ếé, where the library's decoder overflows on the é
            (
                b"\x1b$(ADc\x1b%G\xe1\xba\xbf\x1b%@\xe9",
                b"\x1b$(ADc\x1b%G\xe1\xba\xbf\x1b%@\x1b-A\xe9",
            ),
            // 漢1ế1
            (
                b"\x1b$(B4A\x1b(B1\x1b%G\xe1\xba\xbf\x1b%@1",
                b"\x1b$(B4A\x1b-A1\x1b%G\xe1\xba\xbf\x1b%@\x1b-A1",
            ),
        ] {
            assert!(may_need_rewriting(text));
            assert_eq!(
                rewrite_compound_text(text).as_deref(),
                Some(expected),
                "{}",
                text.escape_ascii()
            );
        }
    }

    #[test]
    fn text_the_client_decodes_correctly_is_left_alone() {
        for text in [
            &b""[..],
            b"(B)",
            // ひらがな
            b"\x1b$(B$R$i$,$J",
            // 你好
            b"\x1b$(ADc\x1b$(B9%",
            // ą1
            b"\x1b-B\xb11",
            // 漢🙂, whose UTF-8 run ends the text
            b"\x1b$(B4A\x1b%G\xf0\x9f\x99\x82\x1b%@",
        ] {
            assert_eq!(rewrite_compound_text(text), None, "{}", text.escape_ascii());
        }
    }

    #[test]
    fn only_the_text_of_a_message_changes() {
        let bytes = |request: &Request| {
            let mut bytes = vec![0; request.size()];
            xim::write(request, &mut bytes);
            bytes
        };
        let commit = |text: &[u8]| Request::Commit {
            input_method_id: 1,
            input_context_id: 2,
            data: CommitData::Chars {
                commited: text.to_vec(),
                syncronous: false,
            },
        };
        let preedit = |text: &[u8]| Request::PreeditDraw {
            input_method_id: 1,
            input_context_id: 2,
            caret: 2,
            chg_first: 0,
            chg_length: 1,
            status: PreeditDrawStatus::empty(),
            preedit_string: text.to_vec(),
            feedbacks: vec![Feedback::UNDERLINE; 2],
        };
        for request in [&commit as &dyn Fn(&[u8]) -> Request, &preedit] {
            // あ1, and あ alone
            assert_eq!(
                rewrite_message(&bytes(&request(b"\x1b$(B$\"\x1b(B1"))),
                Some(bytes(&request(b"\x1b$(B$\"\x1b-A1")))
            );
            assert_eq!(rewrite_message(&bytes(&request(b"\x1b$(B$\""))), None);
            for text in [&b""[..], b"a", b"\x1b$(B$\"\x1b(B1"] {
                assert_eq!(message_text(&bytes(&request(text))), Some(text));
            }
            assert_eq!(message_text(&bytes(&request(b"abc"))[..13]), None);
        }
        // Text that would no longer fit in the message stays as it is.
        let mut long = b"\x1b%G\x1b%@".to_vec();
        long.resize(u16::MAX as usize, b'a');
        assert_eq!(rewrite_message(&bytes(&commit(&long))), None);
        let sync = Request::Sync {
            input_method_id: 1,
            input_context_id: 2,
        };
        for message in [&bytes(&sync)[..], b""] {
            assert_eq!(message_text(message), None);
            assert_eq!(rewrite_message(message), None);
        }
    }

    #[test]
    fn a_rewritten_reply_parses() {
        let request = Request::Commit {
            input_method_id: 1,
            input_context_id: 2,
            data: CommitData::Chars {
                // 漢ế漢, which gets longer
                commited: b"\x1b$(B4A\x1b%G\xe1\xba\xbf\x1b%@4A".to_vec(),
                syncronous: false,
            },
        };
        let mut message = vec![0; request.size()];
        xim::write(&request, &mut message);
        let mut reply = vec![1, 8, 7, 0];
        for field in [
            message.len() as u32 / 4,
            31,
            0,
            message.len() as u32,
            0,
            0,
            0,
        ] {
            reply.extend_from_slice(&field.to_ne_bytes());
        }
        reply.extend_from_slice(&message);

        let rewritten = rewrite_reply(&reply).unwrap();
        let (parsed, rest) = GetPropertyReply::try_parse(&rewritten).unwrap();
        assert!(rest.is_empty());
        assert_eq!((parsed.format, parsed.sequence), (8, 7));
        assert_eq!(parsed.value, rewrite_message(&message).unwrap());

        // The property that names the server, for one, is not a message.
        assert_eq!(rewrite_reply(&reply[..32]), None);
        reply[32] = 60;
        assert_eq!(rewrite_reply(&reply), None);
    }
}
