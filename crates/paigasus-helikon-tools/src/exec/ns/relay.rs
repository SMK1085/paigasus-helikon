//! The relay from the listener in the sandbox to a connector of the host.
//!
//! The worker accepts each connection itself, and copies bytes to a `UnixStream` that the host
//! gives. The client is hostile code in the sandbox. So the number of connections, the memory for
//! each connection and the time without progress all have a limit.

use std::future::Future;
use std::io;
use std::net::{TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::io::unix::AsyncFd;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

/// The time without an `accept` call after an error.
const ACCEPT_BACK_OFF: Duration = Duration::from_millis(100);
/// The size of the copy buffer for one direction, in bytes. A connection has two buffers.
const COPY_BUFFER: usize = 16 * 1024;

/// Opens the host side of a relayed connection.
///
/// The relay calls [`connect`](Self::connect) one time for each connection that a command in the
/// sandbox opens, and copies the bytes in both directions. A closure that returns a future is
/// also a connector.
///
/// If the future gives an error or takes too long, the relay closes the connection of the command.
pub trait RelayConnector: Send + Sync + 'static {
    /// Open a new stream to the peer on the host.
    fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<UnixStream>> + Send>>;
}

impl<F, Fut> RelayConnector for F
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = io::Result<UnixStream>> + Send + 'static,
{
    fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<UnixStream>> + Send>> {
        Box::pin(self())
    }
}

/// The time limits of a relay.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RelaySettings {
    /// A connection closes when no byte moves in either direction for this time.
    pub(crate) idle: Duration,
    /// The most time that one `connect()` can take.
    pub(crate) connect_timeout: Duration,
}

impl Default for RelaySettings {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(60),
            connect_timeout: Duration::from_secs(10),
        }
    }
}

/// The most warnings that the relay writes in a burst.
pub(crate) const WARN_BURST: u32 = 10;
/// The time that gives back one warning after a burst.
pub(crate) const WARN_REFILL: Duration = Duration::from_secs(60);

/// The rate limit of the relay warnings: a token bucket.
///
/// A command can make a warning with each connection. So the relay writes at most
/// [`WARN_BURST`] warnings at once, and then one warning for each [`WARN_REFILL`]. The limiter
/// counts the warnings that it suppresses. One limiter serves all relays of a backend.
pub(crate) struct WarnLimiter {
    state: Mutex<WarnState>,
    /// The number of warnings that `admit` allowed.
    #[cfg(test)]
    written: std::sync::atomic::AtomicU64,
    /// The number of summaries that a dropped relay wrote.
    #[cfg(test)]
    summaries: std::sync::atomic::AtomicU64,
}

struct WarnState {
    tokens: u32,
    /// The time from which the next token refills.
    refilled: tokio::time::Instant,
    /// The warnings that the limiter suppressed since the last written warning or summary.
    suppressed: u64,
}

impl WarnLimiter {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(WarnState {
                tokens: WARN_BURST,
                refilled: tokio::time::Instant::now(),
                suppressed: 0,
            }),
            #[cfg(test)]
            written: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            summaries: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Ask to write one warning.
    ///
    /// `Some(n)` means: write it, and `n` warnings were suppressed before it. `None` means:
    /// suppress it. The limiter counts it.
    pub(crate) fn admit(&self) -> Option<u64> {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = tokio::time::Instant::now();
        let whole = (now.saturating_duration_since(s.refilled).as_secs() / WARN_REFILL.as_secs())
            .min(u64::from(WARN_BURST)) as u32;
        if whole > 0 {
            s.tokens = (s.tokens + whole).min(WARN_BURST);
            s.refilled = if s.tokens == WARN_BURST {
                now
            } else {
                s.refilled + WARN_REFILL * whole
            };
        }
        if s.tokens == WARN_BURST {
            // A full bucket has nothing to refill. The next refill starts at the next use.
            s.refilled = now;
        }
        if s.tokens == 0 {
            s.suppressed += 1;
            return None;
        }
        s.tokens -= 1;
        #[cfg(test)]
        self.written
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Some(std::mem::take(&mut s.suppressed))
    }

    /// Give the number of suppressed warnings, and set it to zero.
    pub(crate) fn take_suppressed(&self) -> u64 {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut s.suppressed)
    }

    /// The number of warnings that `admit` allowed.
    #[cfg(test)]
    fn written(&self) -> u64 {
        self.written.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The number of summaries that dropped relays wrote.
    #[cfg(test)]
    fn summaries(&self) -> u64 {
        self.summaries.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The open count, and no reset.
    #[cfg(test)]
    fn suppressed(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .suppressed
    }
}

/// Write a warning on `paigasus::tools::exec` if the limiter admits it.
///
/// This is the only place in the relay that writes a warning for a command, except the summary of
/// [`RelayHandle`].
macro_rules! relay_warn {
    ($limiter:expr, $($rest:tt)+) => {
        if let Some(suppressed) = $limiter.admit() {
            tracing::warn!(target: "paigasus::tools::exec", suppressed, $($rest)+);
        }
    };
}

/// A relay that runs. A drop stops it.
pub(crate) struct RelayHandle {
    /// This task owns the listener and the [`JoinSet`] with all connections.
    accept_task: JoinHandle<()>,
    /// The limiter of the warnings. The drop writes the summary of the suppressed ones.
    warns: Arc<WarnLimiter>,
}

impl RelayHandle {
    /// Close the listener and all connections. Their permits return.
    ///
    /// The runtime does the work soon after this call, not during it.
    pub(crate) fn stop(self) {
        drop(self);
    }
}

impl Drop for RelayHandle {
    fn drop(&mut self) {
        self.accept_task.abort();
        let suppressed = self.warns.take_suppressed();
        if suppressed > 0 {
            #[cfg(test)]
            self.warns
                .summaries
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tracing::warn!(
                target: "paigasus::tools::exec",
                suppressed,
                "relay warnings were suppressed by the rate limit"
            );
        }
    }
}

/// Accept connections on `listener` and relay each one to a new stream of `connector`.
///
/// Each relayed connection holds one of `permits`. A relay without connections holds none.
///
/// # Panics
///
/// Panics outside a tokio runtime with I/O and time.
pub(crate) fn start_relay(
    listener: OwnedFd,
    permits: Arc<Semaphore>,
    warns: Arc<WarnLimiter>,
    connector: Arc<dyn RelayConnector>,
    settings: RelaySettings,
) -> io::Result<RelayHandle> {
    start_with(listener, permits, warns, connector, settings, |l| {
        l.accept().map(|(stream, _)| stream)
    })
}

/// [`start_relay`] with a replaceable `accept` call, for the tests of the back-off.
fn start_with(
    listener: OwnedFd,
    permits: Arc<Semaphore>,
    warns: Arc<WarnLimiter>,
    connector: Arc<dyn RelayConnector>,
    settings: RelaySettings,
    accept: impl Fn(&TcpListener) -> io::Result<TcpStream> + Send + 'static,
) -> io::Result<RelayHandle> {
    let listener = TcpListener::from(listener);
    listener.set_nonblocking(true)?;
    // `AsyncFd::register` replaces `new`, but only the newest tokio releases have it, and the
    // workspace permits each tokio 1.x. `new` is sound here: `TcpListener` owns one open fd, and
    // nothing replaces it.
    #[allow(deprecated)]
    let listener = AsyncFd::new(listener)?;
    let accept_task = tokio::spawn(accept_loop(
        listener,
        permits,
        warns.clone(),
        connector,
        settings,
        accept,
    ));
    Ok(RelayHandle { accept_task, warns })
}

/// Accept connections until the runtime or the semaphore closes.
///
/// A drop of this future closes the listener and aborts all connections.
async fn accept_loop(
    listener: AsyncFd<TcpListener>,
    permits: Arc<Semaphore>,
    warns: Arc<WarnLimiter>,
    connector: Arc<dyn RelayConnector>,
    settings: RelaySettings,
    accept: impl Fn(&TcpListener) -> io::Result<TcpStream> + Send + 'static,
) {
    let mut tasks = JoinSet::new();
    loop {
        // A `JoinSet` keeps finished tasks. Without this, a command could fill the memory.
        while let Some(ended) = tasks.try_join_next() {
            if let Err(e) = ended {
                relay_warn!(warns, error = %e, "a relay connection task failed");
            }
        }
        // An idle relay holds no permit: other commands of the backend share the semaphore.
        let Ok(mut ready) = listener.readable().await else {
            return;
        };
        let Ok(permit) = permits.clone().acquire_owned().await else {
            return;
        };
        match ready.try_io(|l| accept(l.get_ref())) {
            Ok(Ok(stream)) => {
                tasks.spawn(relay_connection(
                    permit,
                    stream,
                    warns.clone(),
                    connector.clone(),
                    settings,
                ));
                #[cfg(test)]
                PEAK_TASKS.set(PEAK_TASKS.get().max(tasks.len()));
            }
            Ok(Err(e)) => {
                drop(permit);
                match e.raw_os_error() {
                    // Only this one connection failed.
                    Some(libc::ECONNABORTED | libc::EINTR) => continue,
                    // The process or the system has no free fd. The connection stays in the
                    // backlog, so the listener stays readable.
                    Some(libc::EMFILE | libc::ENFILE) => {}
                    _ => relay_warn!(warns, error = %e, "the relay cannot accept a connection"),
                }
                tokio::time::sleep(ACCEPT_BACK_OFF).await;
            }
            // Not readable after all. `try_io` cleared the readiness.
            Err(_would_block) => drop(permit),
        }
    }
}

/// Relay one accepted connection until it ends.
///
/// `_permit` is the first parameter, so it drops last, after both streams are closed.
async fn relay_connection(
    _permit: OwnedSemaphorePermit,
    client: TcpStream,
    warns: Arc<WarnLimiter>,
    connector: Arc<dyn RelayConnector>,
    settings: RelaySettings,
) {
    // `accept` in `std` gives a blocking stream.
    let client = client
        .set_nonblocking(true)
        .and_then(|()| tokio::net::TcpStream::from_std(client));
    let client = match client {
        Ok(client) => client,
        Err(e) => {
            relay_warn!(warns, error = %e, "the relay cannot use an accepted connection");
            return;
        }
    };
    let host = match tokio::time::timeout(settings.connect_timeout, connector.connect()).await {
        Ok(Ok(host)) => host,
        Ok(Err(e)) => {
            relay_warn!(warns, error = %e, "the relay connector failed; the connection closes");
            return;
        }
        Err(_elapsed) => {
            relay_warn!(
                warns,
                timeout = ?settings.connect_timeout,
                "the relay connector took too long; the connection closes"
            );
            return;
        }
    };
    copy_both(client.into_split(), host.into_split(), settings.idle).await;
}

/// The time of the last progress of a connection, in either direction.
struct Progress(Mutex<Instant>);

impl Progress {
    fn mark(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    /// Wait until no byte moved for `idle`.
    async fn idle_for(&self, idle: Duration) {
        loop {
            let last = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
            match idle.checked_sub(last.elapsed()) {
                Some(left) if !left.is_zero() => tokio::time::sleep(left).await,
                _ => return,
            }
        }
    }
}

/// The side of one copy direction that failed.
enum Broken {
    Read,
    Write,
}

/// The client reset the connection. Nothing can reach it.
struct ClientGone;

/// Copy bytes in both directions, each with its own fixed buffer.
///
/// It ends when both directions ended, when the client is gone, or when no byte moves for `idle`.
/// A failure of the host side does not stop the other direction: a host that refuses an upload
/// sends its response and closes, and the client must still get that response. The streams close
/// at the end.
async fn copy_both<CR, CW, HR, HW>(client: (CR, CW), host: (HR, HW), idle: Duration)
where
    CR: AsyncRead + Unpin,
    CW: AsyncWrite + Unpin,
    HR: AsyncRead + Unpin,
    HW: AsyncWrite + Unpin,
{
    let (mut client_read, mut client_write) = client;
    let (mut host_read, mut host_write) = host;
    let progress = Progress(Mutex::new(Instant::now()));
    let upload = async {
        match copy_one(&mut client_read, &mut host_write, &progress).await {
            Ok(()) => Ok(()),
            Err(Broken::Read) => Err(ClientGone),
            Err(Broken::Write) => discard(&mut client_read).await,
        }
    };
    let download = async {
        match copy_one(&mut host_read, &mut client_write, &progress).await {
            Ok(()) => Ok(()),
            // A host that closes with unread bytes gives a reset after its last byte. The client
            // has all bytes that the host sent, so it gets an EOF.
            Err(Broken::Read) => {
                let _ = client_write.shutdown().await;
                Ok(())
            }
            Err(Broken::Write) => Err(ClientGone),
        }
    };
    // The command controls how a connection ends, so there is no log entry.
    tokio::select! {
        _ = async { tokio::try_join!(upload, download) } => {}
        () = progress.idle_for(idle) => {}
    }
}

/// Copy bytes from `from` to `to` until EOF, and then forward the EOF.
async fn copy_one(
    from: &mut (impl AsyncRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
    progress: &Progress,
) -> Result<(), Broken> {
    let mut buf = vec![0u8; COPY_BUFFER];
    loop {
        let len = from.read(&mut buf).await.map_err(|_| Broken::Read)?;
        if len == 0 {
            // This fails only when `to` is closed already.
            let _ = to.shutdown().await;
            return Ok(());
        }
        progress.mark();
        let mut sent = 0;
        while sent < len {
            match to.write(&buf[sent..len]).await {
                Ok(0) | Err(_) => return Err(Broken::Write),
                Ok(n) => sent += n,
            }
            progress.mark();
        }
    }
}

/// Read the rest of an upload that the host does not take, until the client closes.
///
/// A close of a TCP socket with unread bytes sends a reset, and the kernel then drops the part of
/// the response that it did not send yet. These bytes are not progress. So the idle limit still
/// closes the connection of a client that never stops.
async fn discard(client: &mut (impl AsyncRead + Unpin)) -> Result<(), ClientGone> {
    let mut buf = vec![0u8; COPY_BUFFER];
    loop {
        match client.read(&mut buf).await {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(_) => return Err(ClientGone),
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The largest number of entries in a connection set. Each test has its own thread and a
    /// current-thread runtime.
    static PEAK_TASKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Weak;

    use tokio::sync::mpsc;
    use tokio::time::{sleep, timeout};

    use super::*;

    const SEC: Duration = Duration::from_secs(1);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn listener() -> (OwnedFd, SocketAddr) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        (l.into(), addr)
    }

    async fn client(addr: SocketAddr) -> tokio::net::TcpStream {
        tokio::net::TcpStream::connect(addr).await.unwrap()
    }

    /// A connector that counts its calls. The peer sends all bytes back.
    fn echo() -> (Arc<dyn RelayConnector>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let connector = move || {
            count.fetch_add(1, Ordering::SeqCst);
            async {
                let (ours, theirs) = UnixStream::pair()?;
                tokio::spawn(async move {
                    let (mut r, mut w) = theirs.into_split();
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
                Ok(ours)
            }
        };
        (Arc::new(connector), calls)
    }

    /// A connector that gives the peer end of each stream to the test.
    fn handed() -> (Arc<dyn RelayConnector>, mpsc::UnboundedReceiver<UnixStream>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let connector = move || {
            let tx = tx.clone();
            async move {
                let (ours, theirs) = UnixStream::pair()?;
                tx.send(theirs).map_err(io::Error::other)?;
                Ok(ours)
            }
        };
        (Arc::new(connector), rx)
    }

    async fn next_peer(peers: &mut mpsc::UnboundedReceiver<UnixStream>) -> UnixStream {
        timeout(SEC, peers.recv())
            .await
            .expect("no connect() in 1 s")
            .unwrap()
    }

    async fn assert_echo(c: &mut tokio::net::TcpStream) {
        let mut buf = [0u8; 4];
        timeout(SEC, async {
            c.write_all(b"ping").await.unwrap();
            c.read_exact(&mut buf).await.unwrap();
        })
        .await
        .expect("no echo in 1 s");
        assert_eq!(&buf, b"ping");
    }

    /// Read until the relay closes the connection. An EOF and a reset are both a close.
    async fn assert_closes(c: &mut tokio::net::TcpStream, limit: Duration) {
        let mut buf = [0u8; 1024];
        timeout(limit, async {
            while !matches!(c.read(&mut buf).await, Ok(0) | Err(_)) {}
        })
        .await
        .expect("the connection is still open");
    }

    async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
        timeout(5 * SEC, async {
            while !done() {
                sleep(ms(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("not in 5 s: {what}"));
    }

    /// Only the relay tasks hold the connector now. So a dead `Weak` shows that all of them ended.
    async fn assert_all_tasks_end(connector: Weak<dyn RelayConnector>, addr: SocketAddr) {
        eventually("all relay tasks end", || connector.strong_count() == 0).await;
        assert!(
            tokio::net::TcpStream::connect(addr).await.is_err(),
            "the listener is still open"
        );
    }

    #[tokio::test]
    async fn relays_bytes_both_ways() {
        let (fd, addr) = listener();
        let (connector, mut peers) = handed();
        let permits = Arc::new(Semaphore::new(1));
        let _relay = start_relay(
            fd,
            permits,
            Arc::new(WarnLimiter::new()),
            connector,
            RelaySettings::default(),
        )
        .unwrap();
        let mut c = client(addr).await;
        let mut peer = next_peer(&mut peers).await;

        // More than the copy buffers, so each direction needs many reads and writes.
        let up: Vec<u8> = (0..1_000_000u32).map(|i| (i % 251) as u8).collect();
        let down: Vec<u8> = (0..1_000_000u32).map(|i| (i % 241) as u8).collect();
        let (mut got_up, mut got_down) = (vec![0; up.len()], vec![0; down.len()]);
        let (mut cr, mut cw) = c.split();
        let (mut pr, mut pw) = peer.split();
        timeout(10 * SEC, async {
            tokio::try_join!(
                cw.write_all(&up),
                pw.write_all(&down),
                pr.read_exact(&mut got_up),
                cr.read_exact(&mut got_down),
            )
        })
        .await
        .expect("the transfer hangs")
        .unwrap();
        assert!(got_up == up, "the bytes to the peer differ");
        assert!(got_down == down, "the bytes to the client differ");
    }

    #[tokio::test]
    async fn a_struct_can_be_a_connector() {
        struct Fixed(Mutex<Option<UnixStream>>);
        impl RelayConnector for Fixed {
            fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<UnixStream>> + Send>> {
                let stream = self.0.lock().unwrap().take();
                Box::pin(async move { stream.ok_or_else(|| io::Error::other("used")) })
            }
        }
        let (fd, addr) = listener();
        let (ours, mut peer) = UnixStream::pair().unwrap();
        let connector = Arc::new(Fixed(Mutex::new(Some(ours))));
        let permits = Arc::new(Semaphore::new(1));
        let _relay = start_relay(
            fd,
            permits,
            Arc::new(WarnLimiter::new()),
            connector,
            RelaySettings::default(),
        )
        .unwrap();
        client(addr).await.write_all(b"x").await.unwrap();
        assert_eq!(timeout(SEC, peer.read_u8()).await.unwrap().unwrap(), b'x');
    }

    #[tokio::test]
    async fn half_close_is_forwarded() {
        let (fd, addr) = listener();
        let (connector, mut peers) = handed();
        let permits = Arc::new(Semaphore::new(2));
        let _relay = start_relay(
            fd,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector,
            RelaySettings::default(),
        )
        .unwrap();
        timeout(5 * SEC, async {
            // The client closes its write side. The peer can still write.
            let mut c = client(addr).await;
            let mut peer = next_peer(&mut peers).await;
            let mut got = Vec::new();
            c.write_all(b"request").await.unwrap();
            c.shutdown().await.unwrap();
            peer.read_to_end(&mut got).await.unwrap();
            assert_eq!(got, b"request");
            peer.write_all(b"response").await.unwrap();
            peer.shutdown().await.unwrap();
            got.clear();
            c.read_to_end(&mut got).await.unwrap();
            assert_eq!(got, b"response");

            // The peer closes its write side. The client can still write.
            let mut c = client(addr).await;
            let mut peer = next_peer(&mut peers).await;
            peer.shutdown().await.unwrap();
            assert_eq!(c.read(&mut [0; 1]).await.unwrap(), 0);
            c.write_all(b"late").await.unwrap();
            c.shutdown().await.unwrap();
            got.clear();
            peer.read_to_end(&mut got).await.unwrap();
            assert_eq!(got, b"late");
        })
        .await
        .expect("an EOF is not forwarded");
        eventually("the permits return", || permits.available_permits() == 2).await;
    }

    #[tokio::test]
    async fn cap_blocks_accept_at_max() {
        let (fd, addr) = listener();
        let (connector, calls) = echo();
        let permits = Arc::new(Semaphore::new(2));
        let _relay = start_relay(
            fd,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector,
            RelaySettings::default(),
        )
        .unwrap();
        let mut first = client(addr).await;
        let mut second = client(addr).await;
        let mut third = client(addr).await;
        assert_echo(&mut first).await;
        assert_echo(&mut second).await;
        sleep(ms(200)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(permits.available_permits(), 0);

        drop(first);
        assert_echo(&mut third).await;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_echo(&mut second).await;
    }

    #[tokio::test]
    async fn idle_accept_loop_holds_no_permit() {
        let permits = Arc::new(Semaphore::new(1));
        let (fd_a, addr_a) = listener();
        let (fd_b, addr_b) = listener();
        let (connector, _) = echo();
        let settings = RelaySettings::default();
        let _a = start_relay(
            fd_a,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector.clone(),
            settings,
        )
        .unwrap();
        let _b = start_relay(
            fd_b,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector,
            settings,
        )
        .unwrap();
        sleep(ms(100)).await;
        assert_eq!(permits.available_permits(), 1);

        // After a connection, the loop of B tries `accept` again and gets `WouldBlock`. It must
        // give that permit back, so A can work, and then B again.
        for addr in [addr_b, addr_a, addr_b] {
            let mut c = client(addr).await;
            assert_echo(&mut c).await;
            drop(c);
            eventually("the permit returns", || permits.available_permits() == 1).await;
            sleep(ms(50)).await;
            assert_eq!(permits.available_permits(), 1);
        }
    }

    #[tokio::test]
    async fn idle_connection_closes() {
        let idle = ms(600);
        let (fd, addr) = listener();
        let (connector, mut peers) = handed();
        let permits = Arc::new(Semaphore::new(1));
        let settings = RelaySettings {
            idle,
            ..Default::default()
        };
        let _relay = start_relay(
            fd,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector,
            settings,
        )
        .unwrap();
        let mut c = client(addr).await;
        let mut peer = next_peer(&mut peers).await;
        // Traffic in only one direction keeps the connection open for longer than the limit.
        let mut last = Instant::now();
        for _ in 0..8 {
            sleep(ms(100)).await;
            last = Instant::now();
            peer.write_all(b"x").await.unwrap();
            assert_eq!(timeout(SEC, c.read_u8()).await.unwrap().unwrap(), b'x');
        }
        assert_closes(&mut c, 2 * SEC).await;
        assert!(last.elapsed() >= idle, "closed too early");
        eventually("the permit returns", || permits.available_permits() == 1).await;
    }

    /// When the client reads the response.
    #[derive(Clone, Copy, PartialEq)]
    enum Reads {
        /// During the upload, at once.
        AtOnce,
        /// During the upload, after a pause.
        Late,
        /// After the upload.
        Last,
    }

    /// The peer reads the first bytes of an upload, sends a response and closes, like a proxy
    /// that refuses a request. The client must get the full response.
    async fn early_response(size: usize, reads: Reads) {
        let (fd, addr) = listener();
        let (connector, mut peers) = handed();
        let permits = Arc::new(Semaphore::new(1));
        let _relay = start_relay(
            fd,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector,
            RelaySettings::default(),
        )
        .unwrap();
        let upload = vec![1u8; 4 * 1024 * 1024];
        let mut sizes = Vec::new();
        for _ in 0..40 {
            let mut c = client(addr).await;
            let mut peer = next_peer(&mut peers).await;
            let host = tokio::spawn(async move {
                peer.read_exact(&mut [0; 1024]).await.unwrap();
                peer.write_all(&vec![2; size]).await.unwrap();
            });
            let mut got = Vec::new();
            let (mut r, mut w) = c.split();
            // An error is not a panic here: the sizes show all the runs that fail.
            let done = timeout(5 * SEC, async {
                if reads == Reads::Last {
                    let _ = w.write_all(&upload).await;
                    let _ = r.read_to_end(&mut got).await;
                    return;
                }
                let _ = tokio::join!(w.write_all(&upload), async {
                    if reads == Reads::Late {
                        sleep(ms(20)).await;
                    }
                    r.read_to_end(&mut got).await
                });
            });
            done.await.expect("the client hangs");
            sizes.push(got.len());
            host.await.unwrap();
            drop(c);
            eventually("the permit returns", || permits.available_permits() == 1).await;
        }
        let bad = sizes.iter().filter(|n| **n != size).count();
        assert_eq!(bad, 0, "runs without the full response; sizes: {sizes:?}");
    }

    #[tokio::test]
    async fn early_response_is_delivered_during_an_upload() {
        early_response(100_000, Reads::AtOnce).await;
    }

    #[tokio::test]
    async fn early_response_is_delivered_after_an_upload() {
        early_response(100_000, Reads::Last).await;
    }

    /// This response is larger than the receive buffer of the client. So its end is still in the
    /// socket of the relay when the peer closes, and a reset there would lose it.
    #[tokio::test]
    async fn large_early_response_is_delivered_to_a_slow_client() {
        early_response(1_000_000, Reads::Late).await;
    }

    #[tokio::test]
    async fn endless_upload_after_the_response_is_bounded() {
        let (fd, addr) = listener();
        let (connector, mut peers) = handed();
        let permits = Arc::new(Semaphore::new(1));
        let settings = RelaySettings {
            idle: ms(300),
            ..Default::default()
        };
        let _relay = start_relay(
            fd,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector,
            settings,
        )
        .unwrap();
        let mut c = client(addr).await;
        let mut peer = next_peer(&mut peers).await;
        peer.write_all(b"no").await.unwrap();
        drop(peer);
        let chunk = [0u8; 4096];
        timeout(3 * SEC, async {
            while c.write_all(&chunk).await.is_ok() {}
        })
        .await
        .expect("the upload holds the connection");
        eventually("the permit returns", || permits.available_permits() == 1).await;
    }

    /// The idle limit is 60 s here, so it cannot close the connection in time.
    #[tokio::test]
    async fn client_that_disappears_returns_the_permit() {
        let (fd, addr) = listener();
        let (connector, mut peers) = handed();
        let permits = Arc::new(Semaphore::new(1));
        let _relay = start_relay(
            fd,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector,
            RelaySettings::default(),
        )
        .unwrap();
        for case in [
            "large transfer",
            "large transfer, blocked upload",
            "silent peer",
        ] {
            let mut c = client(addr).await;
            let mut peer = next_peer(&mut peers).await;
            // The peer never reads. It stays open until the relay closes the stream.
            let host = tokio::spawn(async move {
                if case == "silent peer" {
                    peer.write_all(b"x").await.unwrap();
                    std::future::pending::<()>().await;
                }
                while peer.write_all(&[0; 64 * 1024]).await.is_ok() {}
            });
            if case == "large transfer, blocked upload" {
                let chunk = [0u8; 64 * 1024];
                // Only a blocked write ends this loop. An error is not the case under test.
                while let Ok(written) = timeout(ms(100), c.write(&chunk)).await {
                    assert!(matches!(written, Ok(1..)), "the upload ended: {written:?}");
                }
            }
            // Unread bytes are in the socket, so this close sends a reset.
            timeout(SEC, c.readable()).await.unwrap().unwrap();
            assert_eq!(permits.available_permits(), 0);
            drop(c);
            timeout(SEC, async {
                while permits.available_permits() == 0 {
                    sleep(ms(5)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("the permit is not back in 1 s: {case}"));
            host.abort();
        }
    }

    #[tokio::test]
    async fn blocked_writer_counts_as_idle() {
        let (fd, addr) = listener();
        let (connector, mut peers) = handed();
        let permits = Arc::new(Semaphore::new(1));
        let settings = RelaySettings {
            idle: ms(200),
            ..Default::default()
        };
        let _relay = start_relay(
            fd,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector,
            settings,
        )
        .unwrap();
        let mut c = client(addr).await;
        let _peer_that_never_reads = next_peer(&mut peers).await;
        let chunk = vec![0u8; 64 * 1024];
        let mut last = Instant::now();
        let mut left = 8 * 1024 * 1024;
        while left > 0 {
            // The relay stops reading when the peer stops, so the writes block and then fail.
            match timeout(SEC, c.write(&chunk)).await.expect("still open") {
                Ok(n) => left -= n.min(left),
                Err(_) => break,
            }
            last = Instant::now();
        }
        assert!(left > 0, "8 MiB went into the buffers");
        assert!(last.elapsed() < SEC);
        eventually("the permit returns", || permits.available_permits() == 1).await;
    }

    /// The client sends one block. A slow peer takes it in parts for longer than the idle limit.
    /// In this time only writes move bytes, and each part must start the limit again.
    #[tokio::test]
    async fn partial_writes_reset_the_idle_limit() {
        const PARTS: usize = 12;
        let (mut client, relay_client) = tokio::io::duplex(COPY_BUFFER);
        let (relay_host, mut host) = tokio::io::duplex(64);
        client.write_all(&[7; 64 * PARTS]).await.unwrap();
        let relay = tokio::spawn(copy_both(
            tokio::io::split(relay_client),
            tokio::io::split(relay_host),
            ms(400),
        ));
        for part in 0..PARTS {
            sleep(ms(60)).await;
            let got = timeout(SEC, host.read_exact(&mut [0; 64])).await;
            assert!(matches!(got, Ok(Ok(_))), "closed at part {part}");
        }
        timeout(SEC, relay)
            .await
            .expect("not idle at the end")
            .unwrap();
    }

    #[tokio::test]
    async fn connector_error_closes_inbound() {
        let (fd, addr) = listener();
        let permits = Arc::new(Semaphore::new(1));
        let connector = Arc::new(|| async { Err(io::Error::other("no sidecar")) });
        let _relay = start_relay(
            fd,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector,
            RelaySettings::default(),
        )
        .unwrap();
        // The second client shows that the loop continues.
        for _ in 0..2 {
            assert_closes(&mut client(addr).await, SEC).await;
            eventually("the permit returns", || permits.available_permits() == 1).await;
        }
    }

    #[tokio::test]
    async fn connector_timeout_closes_inbound() {
        let (fd, addr) = listener();
        let permits = Arc::new(Semaphore::new(1));
        let connector = Arc::new(std::future::pending::<io::Result<UnixStream>>);
        let settings = RelaySettings {
            connect_timeout: ms(100),
            ..Default::default()
        };
        let _relay = start_relay(
            fd,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector,
            settings,
        )
        .unwrap();
        for _ in 0..2 {
            assert_closes(&mut client(addr).await, SEC).await;
            eventually("the permit returns", || permits.available_permits() == 1).await;
        }
    }

    #[tokio::test]
    async fn connector_panic_closes_inbound() {
        struct Bad(AtomicUsize, Arc<dyn RelayConnector>);
        impl RelayConnector for Bad {
            fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<UnixStream>> + Send>> {
                match self.0.fetch_add(1, Ordering::SeqCst) {
                    0 => panic!("expected panic in connect()"),
                    1 => Box::pin(async { panic!("expected panic in the future") }),
                    _ => self.1.connect(),
                }
            }
        }
        let (fd, addr) = listener();
        let permits = Arc::new(Semaphore::new(1));
        let connector = Arc::new(Bad(AtomicUsize::new(0), echo().0));
        let _relay = start_relay(
            fd,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector,
            RelaySettings::default(),
        )
        .unwrap();
        for _ in 0..2 {
            assert_closes(&mut client(addr).await, SEC).await;
            eventually("the permit returns", || permits.available_permits() == 1).await;
        }
        assert_echo(&mut client(addr).await).await;
    }

    #[tokio::test]
    async fn emfile_backs_off() {
        let (fd, addr) = listener();
        let (connector, connects) = echo();
        let permits = Arc::new(Semaphore::new(1));
        let accepts = Arc::new(AtomicUsize::new(0));
        let count = accepts.clone();
        let first_ok = Arc::new(AtomicUsize::new(0));
        let ok_at = first_ok.clone();
        let settings = RelaySettings::default();
        let _relay = start_with(
            fd,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector,
            settings,
            move |l| {
                let call = count.fetch_add(1, Ordering::SeqCst) + 1;
                if call <= 5 {
                    return Err(io::Error::from_raw_os_error(libc::EMFILE));
                }
                let (stream, _) = l.accept()?;
                let _ = ok_at.compare_exchange(0, call, Ordering::SeqCst, Ordering::SeqCst);
                Ok(stream)
            },
        )
        .unwrap();
        let mut c = client(addr).await;
        sleep(ms(300)).await;
        let calls = accepts.load(Ordering::SeqCst);
        assert!((1..=6).contains(&calls), "{calls} accept calls in 300 ms");
        assert_eq!(connects.load(Ordering::SeqCst), 0, "no back-off");
        assert_eq!(permits.available_permits(), 1, "a permit in the back-off");
        eventually("accept works", || connects.load(Ordering::SeqCst) == 1).await;
        assert_eq!(first_ok.load(Ordering::SeqCst), 6);
        assert_echo(&mut c).await;
    }

    #[tokio::test]
    async fn stop_aborts_connections_and_returns_permits() {
        let (fd, addr) = listener();
        let (connector, _) = echo();
        let weak = Arc::downgrade(&connector);
        let permits = Arc::new(Semaphore::new(2));
        let relay = start_relay(
            fd,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector,
            RelaySettings::default(),
        )
        .unwrap();
        // With both permits in use, the loop waits for a permit for the third client.
        let mut clients = [client(addr).await, client(addr).await];
        for c in &mut clients {
            assert_echo(c).await;
        }
        let mut waiting = client(addr).await;
        sleep(ms(50)).await;
        assert_eq!(permits.available_permits(), 0);
        relay.stop();
        for c in &mut clients {
            assert_closes(c, SEC).await;
        }
        assert_closes(&mut waiting, SEC).await;
        eventually("the permits return", || permits.available_permits() == 2).await;
        assert_all_tasks_end(weak, addr).await;
    }

    #[tokio::test]
    async fn drop_ends_an_idle_relay_and_a_pending_connect() {
        for with_client in [false, true] {
            let (fd, addr) = listener();
            let permits = Arc::new(Semaphore::new(1));
            let connector: Arc<dyn RelayConnector> =
                Arc::new(std::future::pending::<io::Result<UnixStream>>);
            // A `fn` item has no state, but the `Arc` still counts its owners.
            let weak = Arc::downgrade(&connector);
            let relay = start_relay(
                fd,
                permits.clone(),
                Arc::new(WarnLimiter::new()),
                connector,
                RelaySettings::default(),
            )
            .unwrap();
            let mut c = None;
            if with_client {
                c = Some(client(addr).await);
                eventually("connect() runs", || permits.available_permits() == 0).await;
            } else {
                sleep(ms(50)).await;
            }
            drop(relay);
            if let Some(c) = &mut c {
                assert_closes(c, SEC).await;
            }
            assert_all_tasks_end(weak, addr).await;
            assert_eq!(permits.available_permits(), 1);
        }
    }

    #[tokio::test]
    async fn stop_ends_the_back_off() {
        let (fd, addr) = listener();
        let (connector, _) = echo();
        let weak = Arc::downgrade(&connector);
        let permits = Arc::new(Semaphore::new(1));
        let settings = RelaySettings::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let relay = start_with(
            fd,
            permits.clone(),
            Arc::new(WarnLimiter::new()),
            connector,
            settings,
            move |_| {
                count.fetch_add(1, Ordering::SeqCst);
                Err(io::Error::from_raw_os_error(libc::ENFILE))
            },
        )
        .unwrap();
        let mut c = client(addr).await;
        eventually("accept fails", || calls.load(Ordering::SeqCst) > 0).await;
        relay.stop();
        assert_closes(&mut c, SEC).await;
        assert_all_tasks_end(weak, addr).await;
        assert_eq!(permits.available_permits(), 1);
    }

    #[tokio::test]
    async fn finished_connections_are_reaped() {
        const CAP: usize = 4;
        PEAK_TASKS.set(0);
        let (fd, addr) = listener();
        let (connector, calls) = echo();
        let permits = Arc::new(Semaphore::new(CAP));
        let _relay = start_relay(
            fd,
            permits,
            Arc::new(WarnLimiter::new()),
            connector,
            RelaySettings::default(),
        )
        .unwrap();
        for _ in 0..1000 {
            assert_echo(&mut client(addr).await).await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1000);
        let peak = PEAK_TASKS.get();
        assert!((1..=CAP + 1).contains(&peak), "{peak} tasks in the set");
    }

    // ---- The rate limit of the warnings ----

    #[tokio::test(start_paused = true)]
    async fn limiter_burst_then_suppress() {
        let l = WarnLimiter::new();
        for _ in 0..WARN_BURST {
            assert_eq!(l.admit(), Some(0));
        }
        assert_eq!(l.admit(), None);
        assert_eq!(l.admit(), None);
        tokio::time::advance(WARN_REFILL).await;
        assert_eq!(l.admit(), Some(2));
        assert_eq!(l.admit(), None);
        assert_eq!(l.take_suppressed(), 1);
        assert_eq!(l.take_suppressed(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn limiter_take_suppressed_resets_the_next_report() {
        let l = WarnLimiter::new();
        for _ in 0..WARN_BURST {
            assert_eq!(l.admit(), Some(0));
        }
        for _ in 0..3 {
            assert_eq!(l.admit(), None);
        }
        assert_eq!(l.take_suppressed(), 3);
        tokio::time::advance(WARN_REFILL).await;
        assert_eq!(l.admit(), Some(0));
    }

    /// A connector that always fails.
    fn failing() -> Arc<dyn RelayConnector> {
        Arc::new(|| async { Err::<UnixStream, _>(io::Error::other("refused")) })
    }

    /// Open `n` clients, and wait until the relay closes each one.
    async fn fail_clients(addr: SocketAddr, n: usize) {
        for _ in 0..n {
            let mut c = client(addr).await;
            assert_closes(&mut c, 5 * SEC).await;
        }
    }

    #[tokio::test]
    async fn many_connector_failures_write_a_limited_number() {
        let (fd, addr) = listener();
        let warns = Arc::new(WarnLimiter::new());
        let started = std::time::Instant::now();
        let _relay = start_relay(
            fd,
            Arc::new(Semaphore::new(8)),
            warns.clone(),
            failing(),
            RelaySettings::default(),
        )
        .unwrap();
        fail_clients(addr, 100).await;
        eventually("all 100 failures are counted", || {
            warns.written() + warns.suppressed() == 100
        })
        .await;
        let limit = u64::from(WARN_BURST) + 1 + started.elapsed().as_secs() / 60;
        assert!(
            warns.written() <= limit,
            "{} warnings, limit {limit}",
            warns.written()
        );
        assert_eq!(warns.written() + warns.suppressed(), 100);
    }

    #[tokio::test]
    async fn relay_drop_takes_the_suppressed_count() {
        let (fd, addr) = listener();
        let warns = Arc::new(WarnLimiter::new());
        let relay = start_relay(
            fd,
            Arc::new(Semaphore::new(8)),
            warns.clone(),
            failing(),
            RelaySettings::default(),
        )
        .unwrap();
        fail_clients(addr, 20).await;
        eventually("all 20 failures are counted", || {
            warns.written() + warns.suppressed() == 20
        })
        .await;
        assert!(warns.suppressed() > 0);
        relay.stop();
        assert_eq!(warns.suppressed(), 0);
        assert_eq!(warns.summaries(), 1);
    }

    #[tokio::test]
    async fn two_relays_share_one_limiter() {
        let (fd_a, addr_a) = listener();
        let (fd_b, addr_b) = listener();
        let warns = Arc::new(WarnLimiter::new());
        let permits = Arc::new(Semaphore::new(8));
        let a = start_relay(
            fd_a,
            permits.clone(),
            warns.clone(),
            failing(),
            RelaySettings::default(),
        )
        .unwrap();
        let b = start_relay(
            fd_b,
            permits,
            warns.clone(),
            failing(),
            RelaySettings::default(),
        )
        .unwrap();
        fail_clients(addr_a, 15).await;
        fail_clients(addr_b, 15).await;
        eventually("all 30 failures are counted", || {
            warns.written() + warns.suppressed() == 30
        })
        .await;
        assert_eq!(warns.written() + 20, 30);
        drop(a);
        drop(b);
        assert_eq!(warns.summaries(), 1);
    }

    #[test]
    fn relay_warns_only_through_the_helper() {
        let src = include_str!("relay.rs");
        let code = src.split("\nmod tests {").next().unwrap();
        assert_eq!(code.matches("tracing::warn!").count(), 2);
    }
}
