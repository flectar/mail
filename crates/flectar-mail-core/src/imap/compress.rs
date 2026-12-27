//! Mail that the server sends compressed (COMPRESS=DEFLATE, RFC 4978), on
//! the connections that download a lot of it.
//!
//! What the server sends is unpacked as it is read. What goes to the server
//! is little, so it is sent as stored blocks, which DEFLATE has for bytes as
//! they are. That needs no compressor and its memory.

use crate::error::{CoreError, Result};
use crate::net::{self, MailStream};
use async_imap::error::Error;
use flate2::{Decompress, FlushDecompress, Status};
use std::collections::HashSet;
use std::fmt::Debug;
use std::io;
use std::pin::Pin;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

/// Servers, as "host:port", that turned compression down or whose compressed
/// stream broke. Later connections go without until the app starts again.
static UNUSABLE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

/// How long a server has to agree, and to answer the first command after it.
const START_TIMEOUT: Duration = Duration::from_secs(10);

/// How many packed bytes wait here to be unpacked. A longer answer to
/// COMPRESS than this isn't one.
const PACKED_BYTES: usize = 8 * 1024;

/// What a stored block begins with: that it isn't the last one, its length
/// and the length's complement (RFC 1951 3.2.4).
const BLOCK_HEAD: usize = 5;

pub(super) fn unusable(server: &str) -> bool {
    UNUSABLE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(server)
}

fn set_unusable(server: &str) {
    UNUSABLE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(server.to_owned());
}

/// The stream of an IMAP session, compressed or as it is.
#[derive(Debug)]
pub struct ImapStream<T = MailStream> {
    inner: T,
    /// Whether the last byte read ended a line, so that async-imap can only
    /// have whole answers left in its buffer.
    at_line_end: bool,
    packed: Option<Box<Packed>>,
}

#[derive(Debug)]
struct Packed {
    /// The server, for [`UNUSABLE`].
    server: String,
    unpacker: Decompress,
    /// What came from the server; `next..end` is still to be unpacked.
    input: Box<[u8]>,
    next: usize,
    end: usize,
    /// The last read filled all the room it was given, so the unpacker may
    /// have more without any input.
    more: bool,
    /// The server ended the compressed stream, and nothing after that counts.
    ended: bool,
    /// The head of the block being sent, how much of it is sent, and how many
    /// of the block's bytes still have to follow.
    head: [u8; BLOCK_HEAD],
    head_sent: usize,
    block_left: usize,
}

impl Packed {
    fn new(server: &str) -> Self {
        Self {
            server: server.to_owned(),
            unpacker: Decompress::new(false),
            input: vec![0; PACKED_BYTES].into_boxed_slice(),
            next: 0,
            end: 0,
            more: false,
            ended: false,
            head: [0; BLOCK_HEAD],
            head_sent: BLOCK_HEAD,
            block_left: 0,
        }
    }

    /// Unpacks into `out` what is here, and returns how many bytes that made.
    fn unpack(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let (taken, made) = (self.unpacker.total_in(), self.unpacker.total_out());
        let status = self
            .unpacker
            .decompress(&self.input[self.next..self.end], out, FlushDecompress::None)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        // Neither is more than the length of a buffer here.
        let taken = (self.unpacker.total_in() - taken) as usize;
        let made = (self.unpacker.total_out() - made) as usize;
        self.next += taken;
        self.more = made == out.len();
        self.ended = status == Status::StreamEnd;
        if made == 0 && !self.ended && self.next < self.end && taken == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the compressed stream doesn't go on",
            ));
        }
        Ok(made)
    }

    /// Sends as much of `buffer` as `inner` takes, in a stored block. A block
    /// that has begun goes on with whatever is written next, since the server
    /// sees no more than the bytes in it.
    fn poll_write<T: AsyncWrite + Unpin>(
        &mut self,
        inner: &mut T,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        if buffer.is_empty() {
            return Poll::Ready(Ok(0));
        }
        if self.block_left == 0 {
            let length = u16::try_from(buffer.len()).unwrap_or(u16::MAX);
            self.head[1..3].copy_from_slice(&length.to_le_bytes());
            self.head[3..].copy_from_slice(&(!length).to_le_bytes());
            self.head_sent = 0;
            self.block_left = usize::from(length);
        }
        loop {
            let head = &self.head[self.head_sent..];
            let body = &buffer[..buffer.len().min(self.block_left)];
            let sent = ready!(if head.is_empty() {
                Pin::new(&mut *inner).poll_write(context, body)
            } else if inner.is_write_vectored() {
                let both = [io::IoSlice::new(head), io::IoSlice::new(body)];
                Pin::new(&mut *inner).poll_write_vectored(context, &both)
            } else {
                Pin::new(&mut *inner).poll_write(context, head)
            })?;
            if sent == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            let of_head = sent.min(head.len());
            self.head_sent += of_head;
            if sent > of_head {
                self.block_left -= sent - of_head;
                return Poll::Ready(Ok(sent - of_head));
            }
        }
    }
}

impl<T> ImapStream<T> {
    pub fn new(inner: T) -> Self {
        Self {
            inner,
            at_line_end: false,
            packed: None,
        }
    }
}

impl<T: AsyncRead + AsyncWrite + Unpin> ImapStream<T> {
    /// Asks the server to compress from now on, and returns whether it does.
    /// The answer is read here rather than by async-imap, which would take
    /// what already follows it compressed for a part of it.
    async fn ask(&mut self, server: &str) -> io::Result<bool> {
        if !self.at_line_end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the server is in the middle of a line",
            ));
        }
        // async-imap's own tags are A0001, A0002 and so on.
        const TAG: &[u8] = b"flectar1 ";
        self.write_all(&[TAG, b"COMPRESS DEFLATE\r\n"].concat())
            .await?;
        self.flush().await?;
        let mut packed = Box::new(Packed::new(server));
        loop {
            let here = &packed.input[packed.next..packed.end];
            if let Some(line_end) = here.iter().position(|byte| *byte == b'\n') {
                let agreed = here[..line_end].strip_prefix(TAG).map(|rest| {
                    let status = rest.split(|byte| byte.is_ascii_whitespace()).next();
                    status.is_some_and(|status| status.eq_ignore_ascii_case(b"OK"))
                });
                packed.next += line_end + 1;
                match agreed {
                    // Something the server tells unasked.
                    None => continue,
                    Some(true) => {
                        self.packed = Some(packed);
                        return Ok(true);
                    }
                    Some(false) if packed.next == packed.end => return Ok(false),
                    Some(false) => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "more came after the server's refusal",
                        ));
                    }
                }
            }
            packed.input.copy_within(packed.next..packed.end, 0);
            packed.end -= packed.next;
            packed.next = 0;
            let room = &mut packed.input[packed.end..];
            if room.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the answer to COMPRESS is too long",
                ));
            }
            match self.inner.read(room).await? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                read => packed.end += read,
            }
        }
    }
}

/// Has the server compress what it sends on `session`, which has no folder
/// open yet, and then names the app to it, if it `takes_id`. Only an answer to
/// a command after the agreement shows that the compressed stream works.
///
/// Returns whether the session can go on, compressed or not. If it can't, the
/// server is left alone with compression, and a new connection works.
pub(super) async fn start<T>(
    session: &mut async_imap::Session<ImapStream<T>>,
    server: &str,
    takes_id: bool,
) -> bool
where
    T: AsyncRead + AsyncWrite + Unpin + Debug + Send,
{
    let started = tokio::time::timeout(net::timeouts::scaled(START_TIMEOUT), async {
        let agreed = session
            .get_mut()
            .ask(server)
            .await
            .map_err(|error| CoreError::Imap(format!("COMPRESS: {error}")))?;
        let answered = if takes_id {
            super::identify_client(session).await
        } else {
            session.noop().await
        };
        match answered {
            Ok(()) | Err(Error::No(_) | Error::Bad(_)) => Ok(agreed),
            Err(error) => Err(super::command_error(error)),
        }
    })
    .await;
    let failure = match started {
        Ok(Ok(true)) => {
            tracing::debug!(%server, "imap connect: the server compresses");
            return true;
        }
        Ok(Ok(false)) => {
            tracing::info!(%server, "imap connect: the server refused to compress");
            set_unusable(server);
            return true;
        }
        Ok(Err(error)) => error.to_string(),
        Err(_) => "timed out".to_owned(),
    };
    tracing::warn!(%server, %failure, "imap connect: compression failed; connecting without it");
    set_unusable(server);
    false
}

impl<T: AsyncRead + Unpin> AsyncRead for ImapStream<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let Some(packed) = &mut this.packed else {
            let before = buffer.filled().len();
            ready!(Pin::new(&mut this.inner).poll_read(context, buffer))?;
            if let Some(last) = buffer.filled()[before..].last() {
                this.at_line_end = *last == b'\n';
            }
            return Poll::Ready(Ok(()));
        };
        if buffer.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        loop {
            if packed.ended {
                return Poll::Ready(Ok(()));
            }
            if packed.more || packed.next < packed.end {
                let made = packed
                    .unpack(buffer.initialize_unfilled())
                    .inspect_err(|_| set_unusable(&packed.server))?;
                if made > 0 {
                    buffer.advance(made);
                    return Poll::Ready(Ok(()));
                }
                continue;
            }
            let mut input = ReadBuf::new(&mut packed.input);
            ready!(Pin::new(&mut this.inner).poll_read(context, &mut input))?;
            packed.next = 0;
            packed.end = input.filled().len();
            if packed.end == 0 {
                return Poll::Ready(Ok(()));
            }
        }
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for ImapStream<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match &mut this.packed {
            Some(packed) => packed.poll_write(&mut this.inner, context, buffer),
            None => Pin::new(&mut this.inner).poll_write(context, buffer),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(context)
    }
}

#[cfg(test)]
#[path = "compress_tests.rs"]
mod tests;
