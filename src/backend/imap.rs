//! IMAP for reading and filing, SMTP for sending.
//!
//! Each signed-in session keeps at most one IMAP connection, reused for a few
//! minutes. Message identifiers are IMAP UIDs and are parsed as numbers before
//! they go anywhere near a command.

use super::{
    Backend, Flag, ListOpts, MailboxInfo, Outgoing, Page, Summary, role_from_name, tls_config,
    valid_folder_name,
};
use crate::{
    config::{Security, ServerCfg},
    error::{Error, Result},
    message,
    search::{ImapSearch, Piece, Sort, SortBy, base_subject},
};
use async_imap::{
    Client, Session,
    imap_proto::{MailboxDatum, RequestId, Response, Status},
    types::NameAttribute,
};
use async_trait::async_trait;
use bytes::Bytes;
use futures::TryStreamExt;
use std::{
    collections::HashMap,
    fmt::Debug,
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    sync::{Mutex, OwnedMutexGuard},
    time::timeout,
};
use tokio_rustls::{TlsConnector, rustls::pki_types::ServerName};

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send + Debug {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Debug> Io for T {}
type Stream = Box<dyn Io>;
type Sess = Session<Stream>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const OP_TIMEOUT: Duration = Duration::from_secs(90);
const IDLE_CLOSE: Duration = Duration::from_secs(240);
const NOOP_AFTER: Duration = Duration::from_secs(25);
/// A kept connection that fails this quickly was already dead: try a new one.
const RETRY_WITHIN: Duration = Duration::from_secs(3);
const PREVIEW_BYTES: usize = 3072;
/// Without the SORT extension the gateway sorts by itself, which means
/// asking the server about every message. Beyond these sizes a folder is
/// shown in the order the server stores it, which is close to arrival order.
const LOCAL_SORT_MAX: usize = 50_000;
const LOCAL_ENVELOPE_SORT_MAX: usize = 15_000;
/// How long a sorted list of identifiers is kept for "load more".
const LISTING_TTL: Duration = Duration::from_secs(600);
/// A search across folders looks at this many folders, and in each at the
/// newest this many matches.
const EVERYWHERE_FOLDERS: usize = 80;
const EVERYWHERE_PER_FOLDER: usize = 400;

/// What the server said it can do, read once after sign-in.
#[derive(Clone, Copy, Default)]
struct Caps {
    mv: bool,
    uid_expunge: bool,
    /// RFC 5256: the server sorts.
    sort: bool,
    /// RFC 5957: by display name rather than by the address's local part.
    sort_display: bool,
    /// RFC 7888: literals may be sent without waiting for a go-ahead.
    literal_plus: bool,
}

#[derive(PartialEq)]
enum Scope {
    One(String),
    Everywhere,
}

/// The identifiers of one list, in order. Kept so that "load more" continues
/// the list the first page began, and so that a folder that has not changed
/// is not sorted again.
struct Listing {
    scope: Scope,
    search: String,
    asked: Sort,
    effective: Sort,
    /// UIDVALIDITY, UIDNEXT and the message count when the list was made.
    state: (Option<u32>, Option<u32>, u32),
    at: Instant,
    /// Folder names for `Scope::Everywhere`; `ids` point into it.
    folders: Vec<String>,
    ids: Vec<(u16, u32)>,
}

#[derive(Default)]
pub struct Slot {
    sess: Option<Sess>,
    used: Option<Instant>,
    caps: Caps,
    listing: Option<Listing>,
    /// Whether the connection was opened for the request now running.
    fresh: bool,
}

/// Connections kept open between requests, one per signed-in session.
#[derive(Clone, Default)]
pub struct Pool {
    slots: Arc<StdMutex<HashMap<String, Arc<Mutex<Slot>>>>>,
}

impl Pool {
    fn slot(&self, key: &str) -> Arc<Mutex<Slot>> {
        self.slots
            .lock()
            .unwrap()
            .entry(key.to_string())
            .or_default()
            .clone()
    }

    /// Drops the session's connection at once. The polite LOGOUT runs in the
    /// background with a short limit, so signing out never waits on the server.
    pub fn forget(&self, key: &str) {
        let Some(slot) = self.slots.lock().unwrap().remove(key) else {
            return;
        };
        tokio::spawn(async move {
            let mut s = slot.lock().await;
            if let Some(mut sess) = s.sess.take() {
                let _ = timeout(Duration::from_secs(3), sess.logout()).await;
            }
        });
    }

    /// Closes connections that have not been used for a while.
    pub fn sweep(&self) {
        let mut slots = self.slots.lock().unwrap();
        slots.retain(|_, slot| match slot.try_lock() {
            Ok(mut s) => {
                let stale = s.used.map(|t| t.elapsed() > IDLE_CLOSE).unwrap_or(true);
                if stale {
                    s.sess = None;
                }
                !stale
            }
            Err(_) => true,
        });
    }
}

pub struct ImapBackend {
    pub cfg: ServerCfg,
    pub user: String,
    pub pass: String,
    pub key: String,
    pub pool: Pool,
}

fn uid_set(ids: &[String]) -> Result<String> {
    if ids.is_empty() || ids.len() > 2000 {
        return Err(Error::bad("between 1 and 2000 messages per request"));
    }
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let n: u32 = id.parse().map_err(|_| Error::bad("invalid message id"))?;
        if n == 0 {
            return Err(Error::bad("invalid message id"));
        }
        out.push(n.to_string());
    }
    Ok(out.join(","))
}

fn check_mailbox(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 1000 || name.chars().any(|c| c.is_control()) {
        return Err(Error::bad("invalid folder"));
    }
    Ok(())
}

fn flag_atom(f: Flag) -> &'static str {
    match f {
        Flag::Seen => "\\Seen",
        Flag::Flagged => "\\Flagged",
        Flag::Answered => "\\Answered",
        Flag::Draft => "\\Draft",
    }
}

async fn tcp(host: &str, port: u16) -> Result<TcpStream> {
    let s = timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .map_err(|_| Error::Unreachable("connect timed out".into()))??;
    let _ = s.set_nodelay(true);
    Ok(s)
}

async fn tls(cfg: &ServerCfg, host: &str, stream: TcpStream) -> Result<Stream> {
    let name = ServerName::try_from(host.to_string())
        .map_err(|_| Error::Unreachable("invalid server name".into()))?;
    let s = TlsConnector::from(tls_config(cfg.tls_insecure))
        .connect(name, stream)
        .await
        .map_err(|e| Error::Unreachable(format!("TLS: {e}")))?;
    Ok(Box::new(s))
}

impl ImapBackend {
    async fn connect(&self) -> Result<(Sess, Caps)> {
        let host = self.cfg.imap_host.as_str();
        let stream = tcp(host, self.cfg.imap_port).await?;
        let client = match self.cfg.imap_security {
            Security::Tls => {
                let mut c = Client::new(tls(&self.cfg, host, stream).await?);
                c.read_response().await?;
                c
            }
            Security::None => {
                let mut c = Client::new(Box::new(stream) as Stream);
                c.read_response().await?;
                c
            }
            Security::Starttls => {
                let mut c = Client::new(stream);
                c.read_response().await?;
                c.run_command_and_check_ok("STARTTLS", None).await?;
                Client::new(tls(&self.cfg, host, c.into_inner()).await?)
            }
        };
        let mut sess = match client.login(&self.user, &self.pass).await {
            Ok(s) => s,
            Err((async_imap::error::Error::No(_), _)) => return Err(Error::BadCredentials),
            Err((e, _)) => return Err(e.into()),
        };
        let c = sess.capabilities().await?;
        let caps = Caps {
            mv: c.has_str("MOVE"),
            uid_expunge: c.has_str("UIDPLUS"),
            sort: c.has_str("SORT"),
            sort_display: c.has_str("SORT=DISPLAY"),
            literal_plus: c.has_str("LITERAL+"),
        };
        Ok((sess, caps))
    }

    /// Hands out this session's connection, opening or reviving it as needed.
    async fn acquire(&self) -> Result<OwnedMutexGuard<Slot>> {
        let mut slot = self.pool.slot(&self.key).lock_owned().await;
        let idle = slot.used.map(|t| t.elapsed() > NOOP_AFTER).unwrap_or(true);
        if idle {
            let alive = match slot.sess.as_mut() {
                Some(sess) => matches!(
                    timeout(Duration::from_secs(8), sess.noop()).await,
                    Ok(Ok(()))
                ),
                None => false,
            };
            if !alive {
                slot.sess = None;
            }
        }
        if slot.sess.is_none() {
            let (sess, caps) = timeout(Duration::from_secs(30), self.connect())
                .await
                .map_err(|_| Error::Unreachable("sign-in timed out".into()))??;
            slot.sess = Some(sess);
            slot.caps = caps;
            slot.listing = None;
            slot.fresh = true;
        } else {
            slot.fresh = false;
        }
        slot.used = Some(Instant::now());
        Ok(slot)
    }
}

/// Runs one unit of IMAP work on the pooled connection. A failure or timeout
/// drops the connection, because its state is no longer known.
macro_rules! with_session {
    ($self:ident, |$s:ident, $caps:ident| $body:expr) => {
        with_session!($self, |$s, $caps, _listing| $body)
    };
    ($self:ident, |$s:ident, $caps:ident, $listing:ident| $body:expr) => {
        with_session!(@once $self, |$s, $caps, $listing| $body).0
    };
    // The result, and whether it came from a connection kept from earlier.
    (@once $self:ident, |$s:ident, $caps:ident, $listing:ident| $body:expr) => {{
        let mut guard = $self.acquire().await?;
        let reused = !guard.fresh;
        let $caps = guard.caps;
        let _ = &$caps;
        let result = {
            let slot: &mut Slot = &mut guard;
            let $listing = &mut slot.listing;
            let _ = &$listing;
            let $s = slot.sess.as_mut().expect("connected");
            match timeout(OP_TIMEOUT, async { $body }).await {
                Ok(r) => r,
                Err(_) => Err(Error::Unreachable("mail server timed out".into())),
            }
        };
        match &result {
            Err(Error::Unreachable(_)) | Err(Error::Internal(_)) => guard.sess = None,
            _ => guard.used = Some(Instant::now()),
        }
        (result, reused)
    }};
}

/// `with_session!` for work that only reads. A connection kept from an
/// earlier request may have been closed by the server in the meantime, which
/// shows as an immediate failure; the work is then done once more on a new
/// connection instead of failing the request.
macro_rules! with_session_retry {
    ($self:ident, |$s:ident, $caps:ident| $body:expr) => {
        with_session_retry!($self, |$s, $caps, _listing| $body)
    };
    ($self:ident, |$s:ident, $caps:ident, $listing:ident| $body:expr) => {{
        let mut again = true;
        loop {
            let began = Instant::now();
            let (result, reused) = with_session!(@once $self, |$s, $caps, $listing| $body);
            let dead = reused
                && began.elapsed() < RETRY_WITHIN
                && matches!(result, Err(Error::Unreachable(_)));
            if dead && again {
                again = false;
                continue;
            }
            break result;
        }
    }};
}

fn role_of(attrs: &[NameAttribute<'_>], display: &str, raw: &str) -> Option<String> {
    for a in attrs {
        let r = match a {
            NameAttribute::Sent => "sent",
            NameAttribute::Drafts => "drafts",
            NameAttribute::Trash => "trash",
            NameAttribute::Junk => "junk",
            NameAttribute::Archive => "archive",
            _ => continue,
        };
        return Some(r.to_string());
    }
    if raw.eq_ignore_ascii_case("INBOX") {
        return Some("inbox".into());
    }
    role_from_name(display)
        .filter(|r| *r != "inbox")
        .map(String::from)
}

async fn expunge(s: &mut Sess, set: &str, uid_expunge: bool) -> Result<()> {
    if uid_expunge {
        let _: Vec<_> = s.uid_expunge(set).await?.try_collect().await?;
    } else {
        let _: Vec<_> = s.expunge().await?.try_collect().await?;
    }
    Ok(())
}

/// APPEND that tolerates what real servers do: untagged responses (a new
/// message count, a flag change) may arrive before the "go ahead" for the
/// literal. The library's own `append` treats those as a failure and leaves
/// the connection in a broken state, so the exchange is done by hand here.
async fn append_message(s: &mut Sess, mailbox: &str, flags: &str, raw: &[u8]) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let quoted = format!("\"{}\"", mailbox.replace('\\', "\\\\").replace('"', "\\\""));
    let id = s
        .run_command(format!("APPEND {quoted} {flags} {{{}}}", raw.len()))
        .await?;
    let lost = || Error::Unreachable("connection lost during APPEND".into());
    loop {
        let resp = s.read_response().await?.ok_or_else(lost)?;
        match resp.parsed() {
            Response::Continue(_) => break,
            Response::Done { tag, .. } if *tag == id => {
                // Refused before the literal was requested: no such folder, over quota, too large.
                return Err(Error::Upstream(
                    "the server refused to store the message".into(),
                ));
            }
            _ => {}
        }
    }
    let io = s.get_mut();
    io.write_all(raw).await?;
    io.write_all(b"\r\n").await?;
    io.flush().await?;
    loop {
        let resp = s.read_response().await?.ok_or_else(lost)?;
        if let Response::Done { tag, status, .. } = resp.parsed() {
            if *tag == id {
                return match status {
                    Status::Ok => Ok(()),
                    _ => Err(Error::Upstream(
                        "the server refused to store the message".into(),
                    )),
                };
            }
        }
    }
}

async fn delimiter(s: &mut Sess) -> Result<String> {
    let names: Vec<_> = s.list(Some(""), Some("\"\"")).await?.try_collect().await?;
    Ok(names
        .first()
        .and_then(|n| n.delimiter())
        .unwrap_or("/")
        .to_string())
}

fn refused(why: Option<&str>) -> Error {
    Error::upstream(format!(
        "the server refused the search: {}",
        why.unwrap_or("no reason given")
    ))
}

/// Sends a command that ends in a search program and returns its tag.
/// Literals go out in one piece when the server allows it; otherwise each
/// one waits for the server's go-ahead, as the base protocol requires.
async fn send_search(
    s: &mut Sess,
    head: &str,
    search: &ImapSearch,
    literal_plus: bool,
) -> Result<RequestId> {
    let lost = || Error::Unreachable("connection lost during search".into());
    let mut line = head.to_string();
    let mut id: Option<RequestId> = None;
    for piece in &search.pieces {
        match piece {
            Piece::Raw(text) => line.push_str(text),
            Piece::Literal(bytes) => {
                // Only text that came from a `String` is ever put here.
                let text = String::from_utf8_lossy(bytes);
                if literal_plus {
                    line.push_str(&format!("{{{}+}}\r\n{}", bytes.len(), text));
                    continue;
                }
                line.push_str(&format!("{{{}}}", bytes.len()));
                match &id {
                    None => id = Some(s.run_command(&line).await?),
                    Some(_) => s.run_command_untagged(&line).await?,
                }
                loop {
                    let resp = s.read_response().await?.ok_or_else(lost)?;
                    match resp.parsed() {
                        Response::Continue { .. } => break,
                        Response::Done { tag, outcome, .. } if Some(tag) == id.as_ref() => {
                            return Err(refused(outcome.information.as_deref()));
                        }
                        _ => {}
                    }
                }
                line = text.into_owned();
            }
        }
    }
    match id {
        None => Ok(s.run_command(&line).await?),
        Some(id) => {
            s.run_command_untagged(&line).await?;
            Ok(id)
        }
    }
}

/// Reads the answer to SEARCH or SORT. Unlike the library's own reader this
/// one tells a refusal from an empty result: a server that rejects the
/// search must not look like a search without matches.
async fn collect_ids(s: &mut Sess, id: RequestId) -> Result<Vec<u32>> {
    let lost = || Error::Unreachable("connection lost during search".into());
    let mut ids = Vec::new();
    loop {
        let resp = s.read_response().await?.ok_or_else(lost)?;
        match resp.parsed() {
            Response::MailboxData(MailboxDatum::Search(v))
            | Response::MailboxData(MailboxDatum::Sort(v)) => ids.extend(v.iter().copied()),
            Response::Done {
                tag,
                status,
                outcome,
            } if *tag == id => {
                return match status {
                    Status::Ok => Ok(ids),
                    _ => Err(refused(outcome.information.as_deref())),
                };
            }
            _ => {}
        }
    }
}

async fn search_uids(s: &mut Sess, caps: Caps, search: &ImapSearch) -> Result<Vec<u32>> {
    let head = if search.utf8 {
        "UID SEARCH CHARSET UTF-8 "
    } else {
        "UID SEARCH "
    };
    let id = send_search(s, head, search, caps.literal_plus).await?;
    collect_ids(s, id).await
}

/// The sort program of RFC 5256. Everything but the date itself falls back
/// on "newest first" among equals.
fn sort_program(sort: Sort, display: bool) -> String {
    let rev = if sort.descending { "REVERSE " } else { "" };
    let key = match sort.by {
        SortBy::Date => return format!("{rev}ARRIVAL"),
        SortBy::From if display => "DISPLAYFROM",
        SortBy::From => "FROM",
        SortBy::To if display => "DISPLAYTO",
        SortBy::To => "TO",
        SortBy::Subject => "SUBJECT",
        SortBy::Size => "SIZE",
    };
    format!("{rev}{key} REVERSE ARRIVAL")
}

async fn sort_uids(
    s: &mut Sess,
    caps: Caps,
    search: &ImapSearch,
    sort: Sort,
) -> Result<Vec<u32>> {
    let head = format!(
        "UID SORT ({}) UTF-8 ",
        sort_program(sort, caps.sort_display)
    );
    let id = send_search(s, &head, search, caps.literal_plus).await?;
    collect_ids(s, id).await
}

/// What the gateway needs to know about a message to sort it by itself.
struct SortKey {
    uid: u32,
    date: i64,
    size: u64,
    text: String,
}

fn compare(a: &SortKey, b: &SortKey, sort: Sort) -> std::cmp::Ordering {
    let newest_first = || b.date.cmp(&a.date).then(b.uid.cmp(&a.uid));
    let primary = match sort.by {
        SortBy::Date => a.date.cmp(&b.date).then(a.uid.cmp(&b.uid)),
        SortBy::Size => a.size.cmp(&b.size),
        SortBy::From | SortBy::To | SortBy::Subject => a.text.cmp(&b.text),
    };
    if sort.descending {
        primary.reverse().then_with(newest_first)
    } else {
        primary.then_with(newest_first)
    }
}

/// Header text as the server hands it over may still be in encoded words
/// (`=?utf-8?q?...?=`). The mail parser already knows how to read those.
fn decode_words(raw: &[u8]) -> String {
    let mut fake = b"Subject: ".to_vec();
    fake.extend(raw.iter().copied().filter(|b| *b != b'\r' && *b != b'\n'));
    fake.extend_from_slice(b"\r\n\r\n");
    mail_parser::MessageParser::default()
        .parse(&fake)
        .and_then(|m| m.subject().map(str::to_string))
        .unwrap_or_else(|| String::from_utf8_lossy(raw).into_owned())
}

fn person_key(list: Option<&Vec<async_imap::imap_proto::Address<'_>>>) -> String {
    let Some(a) = list.and_then(|l| l.first()) else {
        return String::new();
    };
    let name = a.name.as_deref().map(decode_words).unwrap_or_default();
    let name = name.trim().trim_matches('"').trim();
    if !name.is_empty() {
        return name.to_lowercase();
    }
    format!(
        "{}@{}",
        String::from_utf8_lossy(a.mailbox.as_deref().unwrap_or_default()),
        String::from_utf8_lossy(a.host.as_deref().unwrap_or_default())
    )
    .to_lowercase()
}

/// UID sets for FETCH: neighbouring numbers become ranges, and no single
/// command grows beyond a few kilobytes.
fn uid_ranges(sorted: &[u32]) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    while i < sorted.len() {
        let start = sorted[i];
        let mut end = start;
        while i + 1 < sorted.len() && sorted[i + 1] == end + 1 {
            end = sorted[i + 1];
            i += 1;
        }
        i += 1;
        let part = if end > start {
            format!("{start}:{end}")
        } else {
            start.to_string()
        };
        if !cur.is_empty() && cur.len() + part.len() + 1 > 4000 {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(',');
        }
        cur.push_str(&part);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Fetches what is needed to sort `uids` (ascending) by `by`. With `all`
/// the whole folder is asked for in one go.
async fn sort_keys(s: &mut Sess, uids: &[u32], by: SortBy, all: bool) -> Result<Vec<SortKey>> {
    let items = match by {
        SortBy::Date => "(UID INTERNALDATE)",
        SortBy::Size => "(UID INTERNALDATE RFC822.SIZE)",
        SortBy::From | SortBy::To | SortBy::Subject => "(UID INTERNALDATE ENVELOPE)",
    };
    let sets = if all {
        vec!["1:*".to_string()]
    } else {
        uid_ranges(uids)
    };
    let mut out = Vec::with_capacity(uids.len());
    for set in sets {
        let fetched: Vec<_> = s.uid_fetch(&set, items).await?.try_collect().await?;
        for f in &fetched {
            // Another client changing a flag meanwhile shows up here as a
            // FETCH without what was asked for: not an answer.
            let (Some(uid), Some(date)) = (f.uid, f.internal_date()) else {
                continue;
            };
            let text = match (by, f.envelope()) {
                (SortBy::From, Some(e)) => person_key(e.from.as_ref()),
                (SortBy::To, Some(e)) => person_key(e.to.as_ref()),
                (SortBy::Subject, Some(e)) => {
                    base_subject(&e.subject.as_deref().map(decode_words).unwrap_or_default())
                }
                _ => String::new(),
            };
            out.push(SortKey {
                uid,
                date: date.timestamp(),
                size: f.size.unwrap_or(0) as u64,
                text,
            });
        }
    }
    Ok(out)
}

/// The UIDs matching `search` in the selected folder, in the order asked
/// for, and the order they are really in.
async fn ordered_uids(
    s: &mut Sess,
    caps: Caps,
    search: &ImapSearch,
    everything: bool,
    sort: Sort,
) -> Result<(Vec<u32>, Sort)> {
    if caps.sort {
        match sort_uids(s, caps, search, sort).await {
            Ok(uids) => return Ok((uids, sort)),
            // Some servers announce SORT and still refuse a key; sort here then.
            Err(Error::Upstream(_)) => {}
            Err(e) => return Err(e),
        }
    }
    let mut uids = search_uids(s, caps, search).await?;
    uids.sort_unstable();
    uids.dedup();
    let limit = match sort.by {
        SortBy::Date | SortBy::Size => LOCAL_SORT_MAX,
        _ => LOCAL_ENVELOPE_SORT_MAX,
    };
    if uids.len() > limit {
        // Too many to ask about one by one: UIDs grow as mail arrives.
        let effective = if sort.by == SortBy::Date {
            sort
        } else {
            Sort::NEWEST_FIRST
        };
        if effective.descending {
            uids.reverse();
        }
        return Ok((uids, effective));
    }
    if uids.is_empty() {
        return Ok((uids, sort));
    }
    let mut keys = sort_keys(s, &uids, sort.by, everything).await?;
    keys.sort_by(|a, b| compare(a, b, sort));
    Ok((keys.into_iter().map(|k| k.uid).collect(), sort))
}

/// List rows for the given UIDs of the selected folder.
async fn fetch_summaries(s: &mut Sess, uids: &[u32]) -> Result<HashMap<u32, Summary>> {
    let mut by_uid: HashMap<u32, Summary> = HashMap::new();
    if uids.is_empty() {
        return Ok(by_uid);
    }
    let set = uids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let query = format!(
        "(UID FLAGS RFC822.SIZE INTERNALDATE BODY.PEEK[HEADER] BODY.PEEK[TEXT]<0.{PREVIEW_BYTES}>)"
    );
    let fetched: Vec<_> = s.uid_fetch(&set, &query).await?.try_collect().await?;
    for f in &fetched {
        // Without the header it is a flag update from elsewhere, not an answer.
        let (Some(uid), Some(header)) = (f.uid, f.header()) else {
            continue;
        };
        let mut buf = header.to_vec();
        if !buf.ends_with(b"\r\n\r\n") {
            buf.extend_from_slice(b"\r\n");
        }
        buf.extend_from_slice(f.text().unwrap_or_default());
        let mut sum = message::summarize(&buf);
        sum.id = uid.to_string();
        sum.size = f.size.unwrap_or(0) as u64;
        if let Some(d) = f.internal_date() {
            sum.date = Some(d.to_rfc3339());
        }
        for flag in f.flags() {
            use async_imap::types::Flag as F;
            match flag {
                F::Seen => sum.seen = true,
                F::Flagged => sum.flagged = true,
                F::Answered => sum.answered = true,
                F::Draft => sum.draft = true,
                _ => {}
            }
        }
        by_uid.insert(uid, sum);
    }
    Ok(by_uid)
}

impl ImapBackend {
    /// A search through every folder. Each folder is searched in turn, the
    /// matches are put in one order here, and the page is then fetched
    /// folder by folder.
    async fn list_everywhere(&self, opts: &ListOpts) -> Result<Page> {
        let search = opts.query.to_imap();
        let search_key = search.display();
        with_session_retry!(self, |s, caps, listing| {
            let reuse = opts.offset > 0
                && listing.as_ref().is_some_and(|l| {
                    l.scope == Scope::Everywhere
                        && l.search == search_key
                        && l.asked == opts.sort
                        && l.at.elapsed() < LISTING_TTL
                });
            if !reuse {
                let names: Vec<_> = s.list(Some(""), Some("*")).await?.try_collect().await?;
                let folders: Vec<String> = names
                    .iter()
                    .filter(|n| {
                        !n.attributes()
                            .iter()
                            .any(|a| matches!(a, NameAttribute::NoSelect))
                    })
                    .map(|n| n.name().to_string())
                    .filter(|n| check_mailbox(n).is_ok())
                    .take(EVERYWHERE_FOLDERS)
                    .collect();
                let mut hits: Vec<(u16, SortKey)> = Vec::new();
                for (i, name) in folders.iter().enumerate() {
                    // A folder that cannot be opened is skipped; a lost
                    // connection is not something to carry on from.
                    if let Err(e) = s.examine(name).await {
                        match Error::from(e) {
                            e @ Error::Unreachable(_) => return Err(e),
                            _ => continue,
                        }
                    }
                    let mut uids = search_uids(s, caps, &search).await?;
                    if uids.is_empty() {
                        continue;
                    }
                    uids.sort_unstable();
                    uids.dedup();
                    let newest = uids.len().saturating_sub(EVERYWHERE_PER_FOLDER);
                    let keys = sort_keys(s, &uids[newest..], opts.sort.by, false).await?;
                    hits.extend(keys.into_iter().map(|k| (i as u16, k)));
                }
                hits.sort_by(|a, b| compare(&a.1, &b.1, opts.sort).then(a.0.cmp(&b.0)));
                *listing = Some(Listing {
                    scope: Scope::Everywhere,
                    search: search_key.clone(),
                    asked: opts.sort,
                    effective: opts.sort,
                    state: (None, None, 0),
                    at: Instant::now(),
                    folders,
                    ids: hits.into_iter().map(|(f, k)| (f, k.uid)).collect(),
                });
            }
            let l = listing.as_ref().expect("just set");
            let total = l.ids.len();
            let page: Vec<(u16, u32)> = l
                .ids
                .iter()
                .skip(opts.offset)
                .take(opts.limit)
                .copied()
                .collect();
            let mut found: HashMap<(u16, u32), Summary> = HashMap::new();
            let mut wanted: Vec<u16> = page.iter().map(|x| x.0).collect();
            wanted.sort_unstable();
            wanted.dedup();
            for f in wanted {
                let name = &l.folders[f as usize];
                if let Err(e) = s.examine(name).await {
                    match Error::from(e) {
                        e @ Error::Unreachable(_) => return Err(e),
                        _ => continue,
                    }
                }
                let uids: Vec<u32> = page.iter().filter(|x| x.0 == f).map(|x| x.1).collect();
                for (uid, mut sum) in fetch_summaries(s, &uids).await? {
                    sum.mailbox = Some(name.clone());
                    found.insert((f, uid), sum);
                }
            }
            Ok(Page {
                total,
                offset: opts.offset,
                items: page.iter().filter_map(|k| found.remove(k)).collect(),
                sort: opts.sort.by.as_str(),
                descending: opts.sort.descending,
            })
        })
    }
}

#[async_trait]
impl Backend for ImapBackend {
    async fn verify(&self) -> Result<()> {
        self.acquire().await.map(|_| ())
    }

    async fn mailboxes(&self) -> Result<Vec<MailboxInfo>> {
        with_session_retry!(self, |s, _caps| {
            let names: Vec<_> = s.list(Some(""), Some("*")).await?.try_collect().await?;
            let mut out = Vec::with_capacity(names.len());
            let mut seen_roles = std::collections::HashSet::new();
            for n in &names {
                let raw = n.name().to_string();
                let delim = n.delimiter().unwrap_or("/").to_string();
                let display_path = utf7_imap::decode_utf7_imap(raw.clone());
                let (parent, leaf) = match raw.rsplit_once(delim.as_str()) {
                    Some((p, _)) if !p.is_empty() => (
                        Some(p.to_string()),
                        display_path
                            .rsplit_once(delim.as_str())
                            .map(|x| x.1.to_string())
                            .unwrap_or_else(|| display_path.clone()),
                    ),
                    _ => (None, display_path.clone()),
                };
                let selectable = !n
                    .attributes()
                    .iter()
                    .any(|a| matches!(a, NameAttribute::NoSelect));
                let mut role = role_of(n.attributes(), &leaf, &raw);
                // A role belongs to one folder only; top-level folders win.
                if let Some(r) = &role {
                    if (parent.is_some()
                        && r != "inbox"
                        && !n.attributes().iter().any(|a| {
                            matches!(
                                a,
                                NameAttribute::Sent
                                    | NameAttribute::Drafts
                                    | NameAttribute::Trash
                                    | NameAttribute::Junk
                                    | NameAttribute::Archive
                            )
                        }))
                        || !seen_roles.insert(r.clone())
                    {
                        role = None;
                    }
                }
                out.push(MailboxInfo {
                    id: raw,
                    name: if leaf.eq_ignore_ascii_case("INBOX") && parent.is_none() {
                        "Inbox".into()
                    } else {
                        leaf
                    },
                    parent,
                    role,
                    total: 0,
                    unread: 0,
                    selectable,
                });
            }
            for mb in out.iter_mut().filter(|m| m.selectable) {
                if let Ok(st) = s.status(&mb.id, "(MESSAGES UNSEEN)").await {
                    mb.total = st.exists;
                    mb.unread = st.unseen.unwrap_or(0);
                }
            }
            Ok(out)
        })
    }

    async fn list(&self, mailbox: &str, opts: &ListOpts) -> Result<Page> {
        if opts.everywhere && !opts.query.is_empty() {
            return self.list_everywhere(opts).await;
        }
        check_mailbox(mailbox)?;
        let search = opts.query.to_imap();
        let search_key = search.display();
        with_session_retry!(self, |s, caps, listing| {
            let mb = s.select(mailbox).await?;
            let state = (mb.uid_validity, mb.uid_next, mb.exists);
            // "Load more" continues the list the first page began. A first
            // page is only reused while nothing arrived or left, and never
            // when the search looks at marks, which change in place.
            let reuse = listing.as_ref().is_some_and(|l| {
                l.scope == Scope::One(mailbox.to_string())
                    && l.search == search_key
                    && l.asked == opts.sort
                    && l.at.elapsed() < LISTING_TTL
                    && l.state.0 == state.0
                    && (opts.offset > 0 || (l.state == state && !opts.query.depends_on_marks()))
            });
            if !reuse {
                let (uids, effective) =
                    ordered_uids(s, caps, &search, opts.query.is_empty(), opts.sort).await?;
                *listing = Some(Listing {
                    scope: Scope::One(mailbox.to_string()),
                    search: search_key.clone(),
                    asked: opts.sort,
                    effective,
                    state,
                    at: Instant::now(),
                    folders: Vec::new(),
                    ids: uids.into_iter().map(|u| (0, u)).collect(),
                });
            }
            let l = listing.as_ref().expect("just set");
            let total = l.ids.len();
            let page: Vec<u32> = l
                .ids
                .iter()
                .skip(opts.offset)
                .take(opts.limit)
                .map(|x| x.1)
                .collect();
            let effective = l.effective;
            let mut by_uid = fetch_summaries(s, &page).await?;
            Ok(Page {
                total,
                offset: opts.offset,
                items: page.iter().filter_map(|u| by_uid.remove(u)).collect(),
                sort: effective.by.as_str(),
                descending: effective.descending,
            })
        })
    }

    async fn raw(&self, mailbox: &str, id: &str) -> Result<Bytes> {
        check_mailbox(mailbox)?;
        let set = uid_set(&[id.to_string()])?;
        with_session_retry!(self, |s, _caps| {
            s.select(mailbox).await?;
            let fetched: Vec<_> = s
                .uid_fetch(&set, "(UID BODY.PEEK[])")
                .await?
                .try_collect()
                .await?;
            fetched
                .iter()
                .find_map(|f| f.body().map(Bytes::copy_from_slice))
                .ok_or(Error::NotFound)
        })
    }

    async fn set_flag(&self, mailbox: &str, ids: &[String], flag: Flag, on: bool) -> Result<()> {
        check_mailbox(mailbox)?;
        let set = uid_set(ids)?;
        let cmd = format!(
            "{}FLAGS.SILENT ({})",
            if on { "+" } else { "-" },
            flag_atom(flag)
        );
        with_session_retry!(self, |s, _caps| {
            s.select(mailbox).await?;
            let _: Vec<_> = s.uid_store(&set, &cmd).await?.try_collect().await?;
            Ok(())
        })
    }

    async fn move_to(&self, mailbox: &str, ids: &[String], dest: &str) -> Result<()> {
        check_mailbox(mailbox)?;
        check_mailbox(dest)?;
        let set = uid_set(ids)?;
        with_session!(self, |s, caps| {
            s.select(mailbox).await?;
            if caps.mv {
                s.uid_mv(&set, dest).await?;
            } else {
                s.uid_copy(&set, dest).await?;
                let _: Vec<_> = s
                    .uid_store(&set, "+FLAGS.SILENT (\\Deleted)")
                    .await?
                    .try_collect()
                    .await?;
                expunge(s, &set, caps.uid_expunge).await?;
            }
            Ok(())
        })
    }

    async fn destroy(&self, mailbox: &str, ids: &[String]) -> Result<()> {
        check_mailbox(mailbox)?;
        let set = uid_set(ids)?;
        with_session!(self, |s, caps| {
            s.select(mailbox).await?;
            let _: Vec<_> = s
                .uid_store(&set, "+FLAGS.SILENT (\\Deleted)")
                .await?
                .try_collect()
                .await?;
            expunge(s, &set, caps.uid_expunge).await
        })
    }

    async fn append(&self, mailbox: &str, raw: &[u8], flags: &[Flag]) -> Result<()> {
        check_mailbox(mailbox)?;
        let flags = format!(
            "({})",
            flags
                .iter()
                .map(|f| flag_atom(*f))
                .collect::<Vec<_>>()
                .join(" ")
        );
        with_session!(self, |s, _caps| {
            append_message(s, mailbox, &flags, raw).await
        })
    }

    async fn send(&self, out: &Outgoing) -> Result<()> {
        smtp_send(&self.cfg, &self.user, &self.pass, out).await?;
        if self.cfg.save_sent {
            if let Some(sent) = &out.sent_mailbox {
                // The message is already on its way; a failed copy must not look like a failed send.
                if let Err(e) = self.append(sent, &out.copy, &[Flag::Seen]).await {
                    tracing::warn!(error = %e, "sent, but could not store the copy");
                }
            }
        }
        Ok(())
    }

    async fn create_mailbox(&self, parent: Option<&str>, name: &str) -> Result<()> {
        if !valid_folder_name(name) {
            return Err(Error::bad("invalid folder name"));
        }
        if let Some(p) = parent {
            check_mailbox(p)?;
        }
        with_session!(self, |s, _caps| {
            let delim = delimiter(s).await?;
            if name.contains(delim.as_str()) {
                return Err(Error::bad(format!(
                    "folder names cannot contain \"{delim}\""
                )));
            }
            let leaf = utf7_imap::encode_utf7_imap(name.trim().to_string());
            let full = match parent {
                Some(p) => format!("{p}{delim}{leaf}"),
                None => leaf,
            };
            s.create(&full).await?;
            let _ = s.subscribe(&full).await;
            Ok(())
        })
    }

    async fn rename_mailbox(&self, id: &str, name: &str) -> Result<()> {
        check_mailbox(id)?;
        if !valid_folder_name(name) || id.eq_ignore_ascii_case("INBOX") {
            return Err(Error::bad("invalid folder name"));
        }
        with_session!(self, |s, _caps| {
            let delim = delimiter(s).await?;
            if name.contains(delim.as_str()) {
                return Err(Error::bad(format!(
                    "folder names cannot contain \"{delim}\""
                )));
            }
            let leaf = utf7_imap::encode_utf7_imap(name.trim().to_string());
            let full = match id.rsplit_once(delim.as_str()) {
                Some((p, _)) => format!("{p}{delim}{leaf}"),
                None => leaf,
            };
            s.rename(id, &full).await?;
            let _ = s.unsubscribe(id).await;
            let _ = s.subscribe(&full).await;
            Ok(())
        })
    }

    async fn delete_mailbox(&self, id: &str) -> Result<()> {
        check_mailbox(id)?;
        if id.eq_ignore_ascii_case("INBOX") {
            return Err(Error::bad("the inbox cannot be deleted"));
        }
        with_session!(self, |s, _caps| {
            // Leave the folder first in case it is the selected one.
            let _ = s.examine("INBOX").await;
            let _ = s.unsubscribe(id).await;
            s.delete(id).await?;
            Ok(())
        })
    }
}

/// Connects and reads the greeting without signing in. Used by the admin console's test button.
pub async fn probe(cfg: &ServerCfg) -> Result<String> {
    let host = cfg.imap_host.as_str();
    let stream = tcp(host, cfg.imap_port).await?;
    let gone = || Error::Unreachable("no greeting".into());
    match cfg.imap_security {
        Security::Tls => {
            let mut c = Client::new(tls(cfg, host, stream).await?);
            c.read_response().await?.ok_or_else(gone)?;
            Ok("TLS handshake and greeting OK".into())
        }
        Security::None => {
            let mut c = Client::new(Box::new(stream) as Stream);
            c.read_response().await?.ok_or_else(gone)?;
            Ok("greeting OK (unencrypted)".into())
        }
        Security::Starttls => {
            let mut c = Client::new(stream);
            c.read_response().await?.ok_or_else(gone)?;
            c.run_command_and_check_ok("STARTTLS", None).await?;
            tls(cfg, host, c.into_inner()).await?;
            Ok("greeting and STARTTLS OK".into())
        }
    }
}

pub async fn smtp_send(cfg: &ServerCfg, user: &str, pass: &str, out: &Outgoing) -> Result<()> {
    use mail_send::{SmtpClientBuilder, smtp::message::Message};
    if out.recipients.is_empty() {
        return Err(Error::bad("no recipients"));
    }
    let connector = TlsConnector::from(tls_config(cfg.tls_insecure));
    let builder =
        SmtpClientBuilder::new_with_tls_connector(cfg.smtp_host.clone(), cfg.smtp_port, connector)
            .implicit_tls(cfg.smtp_security == Security::Tls)
            .credentials((user.to_string(), pass.to_string()))
            .timeout(Duration::from_secs(60));
    let msg = Message::new(
        out.from.clone(),
        out.recipients.clone(),
        out.wire.as_slice(),
    );
    let map = |e: mail_send::Error| match e {
        mail_send::Error::Io(e) => Error::Unreachable(e.to_string()),
        mail_send::Error::Timeout => Error::Unreachable("SMTP timed out".into()),
        mail_send::Error::AuthenticationFailed(_) => {
            Error::Upstream("the SMTP server did not accept the sign-in".into())
        }
        other => Error::upstream(format!("SMTP: {other}")),
    };
    if cfg.smtp_security == Security::None {
        let mut c = builder.connect_plain().await.map_err(map)?;
        c.send(msg).await.map_err(map)?;
        let _ = c.quit().await;
    } else {
        let mut c = builder.connect().await.map_err(map)?;
        c.send(msg).await.map_err(map)?;
        let _ = c.quit().await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uid_sets_only_take_numbers() {
        assert_eq!(uid_set(&["1".into(), "42".into()]).unwrap(), "1,42");
        assert!(uid_set(&["1 2".into()]).is_err());
        assert!(uid_set(&["1:*".into()]).is_err());
        assert!(uid_set(&["0".into()]).is_err());
        assert!(uid_set(&["1\r\nA1 DELETE x".into()]).is_err());
        assert!(uid_set(&[]).is_err());
    }

    #[test]
    fn sort_programs() {
        let s = |by, descending| Sort { by, descending };
        assert_eq!(sort_program(s(SortBy::Date, true), false), "REVERSE ARRIVAL");
        assert_eq!(sort_program(s(SortBy::Date, false), true), "ARRIVAL");
        assert_eq!(
            sort_program(s(SortBy::From, false), false),
            "FROM REVERSE ARRIVAL"
        );
        assert_eq!(
            sort_program(s(SortBy::From, true), true),
            "REVERSE DISPLAYFROM REVERSE ARRIVAL"
        );
        assert_eq!(
            sort_program(s(SortBy::Size, true), true),
            "REVERSE SIZE REVERSE ARRIVAL"
        );
    }

    #[test]
    fn uid_ranges_are_compact_and_bounded() {
        assert_eq!(uid_ranges(&[]), Vec::<String>::new());
        assert_eq!(uid_ranges(&[1, 2, 3, 7, 9, 10]), vec!["1:3,7,9:10"]);
        let odd: Vec<u32> = (0..5000).map(|i| i * 2 + 1).collect();
        let sets = uid_ranges(&odd);
        assert!(sets.len() > 1 && sets.iter().all(|s| s.len() <= 4000));
        let n: usize = sets.iter().map(|s| s.split(',').count()).sum();
        assert_eq!(n, 5000);
    }

    #[test]
    fn local_sorting() {
        let k = |uid, date, size, text: &str| SortKey {
            uid,
            date,
            size,
            text: text.into(),
        };
        let order = |mut v: Vec<SortKey>, by, descending| {
            v.sort_by(|a, b| compare(a, b, Sort { by, descending }));
            v.into_iter().map(|k| k.uid).collect::<Vec<_>>()
        };
        let set = || {
            vec![
                k(1, 300, 10, "b"),
                k(2, 100, 30, "a"),
                k(3, 200, 20, "b"),
                k(4, 200, 20, "a"),
            ]
        };
        // Storage order does not matter: the date decides, then the UID.
        assert_eq!(order(set(), SortBy::Date, true), vec![1, 4, 3, 2]);
        assert_eq!(order(set(), SortBy::Date, false), vec![2, 3, 4, 1]);
        // Equal keys: newest first, whichever way the key runs.
        assert_eq!(order(set(), SortBy::Subject, false), vec![4, 2, 1, 3]);
        assert_eq!(order(set(), SortBy::Subject, true), vec![1, 3, 4, 2]);
        assert_eq!(order(set(), SortBy::Size, true), vec![2, 4, 3, 1]);
    }

    #[test]
    fn encoded_words_are_read() {
        assert_eq!(decode_words(b"=?utf-8?q?Gr=C3=BC=C3=9Fe?="), "Gr\u{fc}\u{df}e");
        assert_eq!(decode_words(b"plain"), "plain");
        assert_eq!(decode_words(b"a\r\nX-Injected: 1"), "aX-Injected: 1");
    }

    #[test]
    fn mailbox_names_reject_control_characters() {
        assert!(check_mailbox("INBOX").is_ok());
        assert!(check_mailbox("a\r\nb").is_err());
        assert!(check_mailbox("").is_err());
    }
}
