use super::*;
use crate::error::Result;
use crate::imap::{ImapCredentials, Session, Traffic, connect_offered, fetch_full, select};
use crate::models::{ConnectionSecurity, MailConnectionSettings};
use flate2::{Compress, Compression, FlushCompress};
use std::collections::VecDeque;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

/// What a server compresses, each part flushed as it is sent.
struct Packer(Compress);

impl Packer {
    fn new() -> Self {
        Self(Compress::new(Compression::default(), false))
    }

    fn pack(&mut self, text: &[u8], flush: FlushCompress) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len() + 1024);
        let before = self.0.total_in();
        self.0.compress_vec(text, &mut out, flush).unwrap();
        assert_eq!((self.0.total_in() - before) as usize, text.len());
        assert!(out.len() < out.capacity());
        out
    }

    fn sent(&mut self, text: &[u8]) -> Vec<u8> {
        self.pack(text, FlushCompress::Sync)
    }
}

/// A line that hands on what the server sent in the given pieces, and takes
/// at most `takes` bytes of a write.
struct Line {
    pieces: VecDeque<Vec<u8>>,
    written: Vec<u8>,
    takes: usize,
    vectored: bool,
    /// Every other write has to wait.
    waits: bool,
    waited: bool,
}

impl Line {
    fn new(pieces: impl IntoIterator<Item = Vec<u8>>) -> Self {
        Self {
            pieces: pieces.into_iter().collect(),
            written: Vec::new(),
            takes: usize::MAX,
            vectored: false,
            waits: false,
            waited: false,
        }
    }
}

impl AsyncRead for Line {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if let Some(mut piece) = self.pieces.pop_front() {
            let rest = piece.split_off(piece.len().min(buffer.remaining()));
            buffer.put_slice(&piece);
            if !rest.is_empty() {
                self.pieces.push_front(rest);
            }
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Line {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll_write_vectored(context, &[io::IoSlice::new(buffer)])
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffers: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        if self.waits && !self.waited {
            self.waited = true;
            context.waker().wake_by_ref();
            return Poll::Pending;
        }
        self.waited = false;
        let all: Vec<u8> = buffers
            .iter()
            .flat_map(|part| part.iter().copied())
            .collect();
        let taken = all.len().min(self.takes);
        self.written.extend_from_slice(&all[..taken]);
        Poll::Ready(Ok(taken))
    }

    fn is_write_vectored(&self) -> bool {
        self.vectored
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn compressed(line: Line, server: &str) -> ImapStream<Line> {
    ImapStream {
        inner: line,
        at_line_end: true,
        packed: Some(Box::new(Packed::new(server))),
    }
}

/// Everything `stream` yields, read `room` bytes at a time.
async fn read_all(stream: &mut ImapStream<Line>, room: usize) -> io::Result<Vec<u8>> {
    let mut all = Vec::new();
    let mut buffer = vec![0; room];
    loop {
        match stream.read(&mut buffer).await? {
            0 => return Ok(all),
            read => all.extend_from_slice(&buffer[..read]),
        }
    }
}

fn unpacked(packed: &[u8]) -> Vec<u8> {
    let mut unpacker = Decompress::new(false);
    let mut out = Vec::with_capacity(packed.len() + 1);
    unpacker
        .decompress_vec(packed, &mut out, FlushDecompress::None)
        .unwrap();
    assert_eq!(unpacker.total_in() as usize, packed.len());
    out
}

#[tokio::test]
async fn answers_are_the_same_wherever_the_line_cuts_them() {
    let answers: [&[u8]; 3] = [
        b"* 1 FETCH (UID 7 FLAGS (\\Seen) BODY[TEXT] {24}\r\nthe same, the same, the.)\r\n",
        b"* 2 FETCH (UID 8 FLAGS () BODY[TEXT] {24}\r\nthe same, the same, the.)\r\n",
        b"A0003 OK Fetch completed.\r\n",
    ];
    let mut packer = Packer::new();
    let packed: Vec<u8> = answers.iter().flat_map(|part| packer.sent(part)).collect();
    let plain = answers.concat();
    assert!(packed.len() < plain.len());
    for room in [1, 7, plain.len(), 4096] {
        for cut in 1..packed.len() {
            let (start, rest) = packed.split_at(cut);
            let line = Line::new([start.to_vec(), rest.to_vec()]);
            let mut stream = compressed(line, "cut.example:143");
            assert_eq!(read_all(&mut stream, room).await.unwrap(), plain, "{cut}");
        }
        let line = Line::new(packed.iter().map(|byte| vec![*byte]));
        let mut stream = compressed(line, "cut.example:143");
        assert_eq!(read_all(&mut stream, room).await.unwrap(), plain);
    }
    assert!(!unusable("cut.example:143"));
}

#[tokio::test]
async fn a_long_command_arrives_whole_however_little_the_line_takes() {
    let command: Vec<u8> = (0..200_000u32).map(|n| (n % 251) as u8).collect();
    for vectored in [false, true] {
        for waits in [false, true] {
            for takes in [1, 3, 5, 6, 4096, 70_000, usize::MAX] {
                let mut line = Line::new([]);
                (line.vectored, line.waits, line.takes) = (vectored, waits, takes);
                let mut stream = compressed(line, "long.example:143");
                // As async-imap writes a command.
                let long = &command[..if takes < 100 { 70_000 } else { command.len() }];
                for part in [b"A0001".as_slice(), b" ", long, b"\r\n"] {
                    stream.write_all(part).await.unwrap();
                }
                assert_eq!(
                    unpacked(&stream.inner.written),
                    [b"A0001 ".as_slice(), long, b"\r\n"].concat()
                );
            }
        }
    }
}

#[tokio::test]
async fn a_write_that_is_given_up_leaves_the_next_one_whole() {
    let mut line = Line::new([]);
    (line.vectored, line.takes) = (true, 8);
    let mut stream = compressed(line, "given-up.example:143");
    // Eight bytes are the block's head and three of its ten.
    assert_eq!(stream.write(b"0123456789").await.unwrap(), 3);
    stream.write_all(b"ab").await.unwrap();
    stream.write_all(b"a longer command\r\n").await.unwrap();
    assert_eq!(
        unpacked(&stream.inner.written),
        b"012aba longer command\r\n"
    );
}

#[tokio::test]
async fn nothing_is_unpacked_ahead_of_what_is_read() {
    let zeros = vec![0; 16 * 1024 * 1024];
    let packed = Packer::new().sent(&zeros);
    assert!(packed.len() < 32 * 1024);
    let mut stream = compressed(Line::new([packed]), "far-more.example:143");
    let mut buffer = [1; 4096];
    for _ in 0..10 {
        stream.read_exact(&mut buffer).await.unwrap();
        assert_eq!(buffer, [0; 4096]);
    }
    let unpacker = &stream.packed.as_ref().unwrap().unpacker;
    assert_eq!(unpacker.total_out(), 10 * 4096);
}

#[tokio::test]
async fn what_follows_the_end_of_the_stream_is_left_out() {
    let mut sent = Packer::new().pack(b"* BYE\r\n", FlushCompress::Finish);
    sent.extend_from_slice(b"* 1 EXISTS\r\n");
    let mut stream = compressed(Line::new([sent]), "ended.example:143");
    assert_eq!(read_all(&mut stream, 4096).await.unwrap(), b"* BYE\r\n");
}

#[tokio::test]
async fn a_damaged_stream_is_an_error_and_the_server_is_remembered() {
    let mut packer = Packer::new();
    let good = packer.sent(b"* 1 EXISTS\r\n");
    // A block of the type that doesn't exist.
    let line = Line::new([good, vec![0xff; 64]]);
    let mut stream = compressed(line, "damaged.example:143");
    let error = read_all(&mut stream, 4096).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(unusable("damaged.example:143"));
}

/// How a server answers COMPRESS.
#[derive(Clone, Copy, PartialEq)]
enum Answer {
    Compresses,
    Refuses,
    /// It agrees, and what follows isn't compressed.
    Garbage,
    /// It agrees and closes the connection.
    HangsUp,
    /// It compresses, and closes in the middle of a message.
    EndsInAMessage,
}

/// A server with one message, which passes on the commands of all its
/// connections.
async fn server(answer: Answer) -> (u16, mpsc::UnboundedReceiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tell, commands) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            tokio::spawn(converse(tcp, answer, tell.clone()));
        }
    });
    (port, commands)
}

/// The client's side of a connection, unpacked once it is compressed.
async fn next_line(
    read: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    unpacker: Option<&mut Decompress>,
    rest: &mut Vec<u8>,
) -> Option<String> {
    if let Some(unpacker) = unpacker {
        while !rest.contains(&b'\n') {
            let input = read.fill_buf().await.ok()?;
            if input.is_empty() {
                return None;
            }
            let length = input.len();
            rest.reserve(length + 1);
            unpacker
                .decompress_vec(input, rest, FlushDecompress::None)
                .unwrap();
            read.consume(length);
        }
        let end = rest.iter().position(|byte| *byte == b'\n').unwrap();
        let line = rest.drain(..=end).collect();
        return Some(String::from_utf8(line).unwrap());
    }
    let mut line = String::new();
    (read.read_line(&mut line).await.ok()? > 0).then_some(line)
}

async fn converse(tcp: TcpStream, answer: Answer, tell: mpsc::UnboundedSender<String>) {
    const MESSAGE: &str = "Subject: one\r\n\r\nthe same, the same, the same\r\n";
    let (read, mut write) = tcp.into_split();
    let (mut read, mut rest) = (BufReader::new(read), Vec::new());
    let mut packer: Option<(Packer, Decompress)> = None;
    write.write_all(b"* OK ready\r\n").await.unwrap();
    loop {
        let unpacker = packer.as_mut().map(|(_, unpacker)| unpacker);
        let Some(line) = next_line(&mut read, unpacker, &mut rest).await else {
            return;
        };
        let (tag, command) = line.trim_end().split_once(' ').unwrap();
        let verb = command.split(' ').next().unwrap();
        let _ = tell.send(if packer.is_some() {
            format!("packed {verb}")
        } else {
            verb.to_owned()
        });
        let mut agreed = false;
        let mut reply = match verb {
            "CAPABILITY" => "* CAPABILITY IMAP4rev1 ID COMPRESS=DEFLATE\r\n".to_owned(),
            "ID" => "* ID NIL\r\n".to_owned(),
            "SELECT" => "* 1 EXISTS\r\n* OK [UIDVALIDITY 1] ok\r\n".to_owned(),
            "UID" => format!(
                "* 1 FETCH (UID 1 BODY[] {{{}}}\r\n{MESSAGE})\r\n",
                MESSAGE.len()
            ),
            "COMPRESS" if answer == Answer::Refuses => {
                let refusal = format!("{tag} NO not today\r\n");
                write.write_all(refusal.as_bytes()).await.unwrap();
                continue;
            }
            "COMPRESS" => {
                agreed = true;
                "* OK something else\r\n".to_owned()
            }
            _ => String::new(),
        };
        let cut = answer == Answer::EndsInAMessage && packer.is_some() && verb == "UID";
        if cut {
            reply.truncate(reply.len() - 20);
        } else {
            reply.push_str(&format!("{tag} OK done\r\n"));
        }
        let sent = match &mut packer {
            Some((packer, _)) => packer.sent(reply.as_bytes()),
            None => reply.into_bytes(),
        };
        write.write_all(&sent).await.unwrap();
        if cut || (agreed && answer == Answer::HangsUp) {
            return;
        }
        if agreed && answer == Answer::Garbage {
            write.write_all(&[0xff; 64]).await.unwrap();
        } else if agreed {
            packer = Some((Packer::new(), Decompress::new(false)));
        }
    }
}

async fn connect(port: u16, traffic: Traffic) -> Session {
    let credentials = ImapCredentials::Password {
        user: "user".into(),
        password: "password".into(),
    };
    let settings = MailConnectionSettings::new(ConnectionSecurity::None, ConnectionSecurity::None);
    let owner = net::proxy::Owner::App;
    let connected = connect_offered(traffic, owner, "127.0.0.1", port, credentials, &settings);
    connected.await.unwrap().0
}

fn commands(told: &mut mpsc::UnboundedReceiver<String>) -> Vec<String> {
    std::iter::from_fn(|| told.try_recv().ok()).collect()
}

const PLAIN_SIGN_IN: [&str; 4] = ["CAPABILITY", "LOGIN", "CAPABILITY", "ID"];

async fn read_message(session: &mut Session) -> Result<Option<Vec<u8>>> {
    select(session, "INBOX").await?;
    fetch_full(session, 1).await
}

#[tokio::test]
async fn a_connection_for_a_lot_of_mail_is_compressed_and_no_other() {
    let (port, mut told) = server(Answer::Compresses).await;
    let mut session = connect(port, Traffic::Bulk).await;
    let message = read_message(&mut session).await.unwrap().unwrap();
    assert!(message.ends_with(b"the same, the same, the same\r\n"));
    assert_eq!(
        commands(&mut told),
        [
            "CAPABILITY",
            "LOGIN",
            "CAPABILITY",
            "COMPRESS",
            "packed ID",
            "packed SELECT",
            "packed UID"
        ]
    );
    connect(port, Traffic::Little).await;
    assert_eq!(commands(&mut told), PLAIN_SIGN_IN);
}

#[tokio::test]
async fn a_server_that_refuses_is_asked_once() {
    let (port, mut told) = server(Answer::Refuses).await;
    let mut session = connect(port, Traffic::Bulk).await;
    assert!(read_message(&mut session).await.unwrap().is_some());
    assert_eq!(
        commands(&mut told),
        [
            "CAPABILITY",
            "LOGIN",
            "CAPABILITY",
            "COMPRESS",
            "ID",
            "SELECT",
            "UID"
        ]
    );
    connect(port, Traffic::Bulk).await;
    assert_eq!(commands(&mut told), PLAIN_SIGN_IN);
}

#[tokio::test]
async fn the_work_goes_on_without_where_the_stream_breaks_at_once() {
    for answer in [Answer::Garbage, Answer::HangsUp] {
        let (port, mut told) = server(answer).await;
        let mut session = connect(port, Traffic::Bulk).await;
        assert!(read_message(&mut session).await.unwrap().is_some());
        // The server that sent garbage may have read an ID it can't make out.
        let all = commands(&mut told);
        assert_eq!(all[..4], ["CAPABILITY", "LOGIN", "CAPABILITY", "COMPRESS"]);
        assert!(all.ends_with(&[
            "CAPABILITY".to_owned(),
            "LOGIN".to_owned(),
            "CAPABILITY".to_owned(),
            "ID".to_owned(),
            "SELECT".to_owned(),
            "UID".to_owned(),
        ]));
        assert!(unusable(&format!("127.0.0.1:{port}")));
    }
}

#[tokio::test]
async fn an_end_in_the_middle_of_a_message_is_an_error() {
    let (port, _told) = server(Answer::EndsInAMessage).await;
    let mut session = connect(port, Traffic::Bulk).await;
    let error = read_message(&mut session).await.unwrap_err();
    assert!(matches!(error, CoreError::Imap(_)), "{error}");
    // A line can break anywhere, so this says nothing about the server.
    assert!(!unusable(&format!("127.0.0.1:{port}")));
}
