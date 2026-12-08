//! Minimal SOCKS5 (RFC 1928/1929) proxy: CONNECT only, username/password auth.
use std::{env, net::{IpAddr, SocketAddr}, sync::Arc, time::Duration};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::{TcpListener, TcpStream}, sync::Semaphore, time::timeout};

type R<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Cfg { user: Vec<u8>, pass: Vec<u8>, idle: Duration, allow_private: bool }

fn env_or(k: &str, d: &str) -> String { env::var(k).unwrap_or_else(|_| d.to_string()) }

#[tokio::main(flavor = "current_thread")]
async fn main() -> R<()> {
    raise_nofile();
    let cfg = Arc::new(Cfg {
        user: env::var("PROXY_USER").expect("PROXY_USER not set").into_bytes(),
        pass: env::var("PROXY_PASS").expect("PROXY_PASS not set").into_bytes(),
        idle: Duration::from_secs(env_or("IDLE_TIMEOUT", "900").parse()?),
        allow_private: env_or("ALLOW_PRIVATE", "0") == "1",
    });
    let max: usize = env_or("MAX_CONN", "2000").parse()?;
    let sem = Arc::new(Semaphore::new(max));
    let listener = TcpListener::bind(env_or("LISTEN", "0.0.0.0:1080")).await?;
    eprintln!("socks5 listening on {}", listener.local_addr()?);
    loop {
        let (sock, peer) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => { eprintln!("accept: {e}"); tokio::time::sleep(Duration::from_millis(100)).await; continue; }
        };
        let Ok(permit) = sem.clone().try_acquire_owned() else { continue }; // over limit: drop
        let cfg = cfg.clone();
        tokio::spawn(async move {
            if let Err(e) = handle(sock, &cfg).await { eprintln!("{peer}: {e}"); }
            drop(permit);
        });
    }
}

/// Each connection uses 2 sockets + 2 pipes (6 fds); lift the soft limit to the hard one.
fn raise_nofile() {
    unsafe {
        let mut l: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 {
            l.rlim_cur = l.rlim_max;
            libc::setrlimit(libc::RLIMIT_NOFILE, &l);
        }
    }
}

fn keepalive(s: &TcpStream) {
    let ka = socket2::TcpKeepalive::new().with_time(Duration::from_secs(30)).with_interval(Duration::from_secs(10));
    let _ = socket2::SockRef::from(s).set_tcp_keepalive(&ka);
    let _ = s.set_nodelay(true);
}

async fn handle(mut c: TcpStream, cfg: &Cfg) -> R<()> {
    keepalive(&c);
    let mut up = timeout(Duration::from_secs(20), handshake(&mut c, cfg)).await.map_err(|_| "handshake timeout")??;
    keepalive(&up);
    relay(&mut c, &mut up, cfg.idle).await
}

async fn handshake(c: &mut TcpStream, cfg: &Cfg) -> R<TcpStream> {
    // greeting
    let mut h = [0u8; 2];
    c.read_exact(&mut h).await?;
    if h[0] != 5 { return Err("not socks5".into()); }
    let mut methods = vec![0u8; h[1] as usize];
    c.read_exact(&mut methods).await?;
    if !methods.contains(&2) { c.write_all(&[5, 0xff]).await?; return Err("no user/pass method".into()); }
    c.write_all(&[5, 2]).await?;
    // RFC 1929 auth
    let mut v = [0u8; 2];
    c.read_exact(&mut v).await?;
    let mut user = vec![0u8; v[1] as usize];
    c.read_exact(&mut user).await?;
    let mut plen = [0u8; 1];
    c.read_exact(&mut plen).await?;
    let mut pass = vec![0u8; plen[0] as usize];
    c.read_exact(&mut pass).await?;
    if !(ct_eq(&user, &cfg.user) & ct_eq(&pass, &cfg.pass)) { c.write_all(&[1, 1]).await?; return Err("bad auth".into()); }
    c.write_all(&[1, 0]).await?;
    // request
    let mut r = [0u8; 4];
    c.read_exact(&mut r).await?;
    if r[1] != 1 { reply(c, 7).await?; return Err("only CONNECT supported".into()); }
    let host: String = match r[3] {
        1 => { let mut a = [0u8; 4]; c.read_exact(&mut a).await?; IpAddr::from(a).to_string() }
        4 => { let mut a = [0u8; 16]; c.read_exact(&mut a).await?; IpAddr::from(a).to_string() }
        3 => { let mut l = [0u8; 1]; c.read_exact(&mut l).await?; let mut d = vec![0u8; l[0] as usize]; c.read_exact(&mut d).await?; String::from_utf8(d)? }
        _ => { reply(c, 8).await?; return Err("bad atyp".into()); }
    };
    let port = c.read_u16().await?;
    let addrs: Vec<SocketAddr> = match timeout(Duration::from_secs(10), tokio::net::lookup_host((host.as_str(), port))).await {
        Ok(Ok(a)) => a.filter(|a| cfg.allow_private || is_public(a.ip())).collect(),
        _ => { reply(c, 4).await?; return Err(format!("dns failed: {host}").into()); }
    };
    if addrs.is_empty() { reply(c, 2).await?; return Err(format!("blocked/no address: {host}").into()); }
    let mut last = None;
    for a in addrs {
        match timeout(Duration::from_secs(10), TcpStream::connect(a)).await {
            Ok(Ok(s)) => { reply(c, 0).await?; return Ok(s); }
            Ok(Err(e)) => last = Some(e.to_string()),
            Err(_) => last = Some("connect timeout".into()),
        }
    }
    reply(c, 5).await?;
    Err(format!("connect {host}:{port}: {}", last.unwrap_or_default()).into())
}

async fn reply(c: &mut TcpStream, code: u8) -> R<()> {
    c.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    Ok(())
}

/// Bidirectional zero-copy relay (Linux splice through a pipe). Closes when both
/// directions finish or nothing moves for `idle`.
async fn relay(a: &mut TcpStream, b: &mut TcpStream, idle: Duration) -> R<()> {
    let last = Activity::new();
    let (a, b) = (&*a, &*b);
    let both = async { tokio::try_join!(pump(a, b, &last), pump(b, a, &last)) };
    let watchdog = async {
        loop {
            tokio::time::sleep_until(last.get() + idle).await;
            if last.get() + idle <= tokio::time::Instant::now() { return; }
        }
    };
    tokio::select! { r = both => { r?; } _ = watchdog => {} }
    Ok(())
}

/// Last-traffic timestamp (atomic so the connection future stays Send).
struct Activity(tokio::time::Instant, std::sync::atomic::AtomicU64);
impl Activity {
    fn new() -> Self { Self(tokio::time::Instant::now(), 0.into()) }
    fn touch(&self) { self.1.store(self.0.elapsed().as_millis() as u64, std::sync::atomic::Ordering::Relaxed) }
    fn get(&self) -> tokio::time::Instant { self.0 + Duration::from_millis(self.1.load(std::sync::atomic::Ordering::Relaxed)) }
}

struct Pipe(i32, i32);
impl Drop for Pipe {
    fn drop(&mut self) { unsafe { libc::close(self.0); libc::close(self.1); } }
}

/// One direction: src socket -> pipe -> dst socket, never copying to userspace.
async fn pump(src: &TcpStream, dst: &TcpStream, last: &Activity) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    use tokio::io::Interest;
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let pipe = Pipe(fds[0], fds[1]);
    let flags = libc::SPLICE_F_MOVE | libc::SPLICE_F_NONBLOCK;
    let splice = |from: i32, to: i32, len: usize| {
        let n = unsafe { libc::splice(from, std::ptr::null_mut(), to, std::ptr::null_mut(), len, flags) };
        if n < 0 { Err(std::io::Error::last_os_error()) } else { Ok(n as usize) }
    };
    loop {
        let n = loop {
            src.readable().await?;
            match src.try_io(Interest::READABLE, || splice(src.as_raw_fd(), pipe.1, 1 << 20)) {
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                r => break r?,
            }
        };
        if n == 0 {
            // EOF: half-close the other side
            let _ = socket2::SockRef::from(dst).shutdown(std::net::Shutdown::Write);
            return Ok(());
        }
        last.touch();
        let mut left = n;
        while left > 0 {
            dst.writable().await?;
            match dst.try_io(Interest::WRITABLE, || splice(pipe.0, dst.as_raw_fd(), left)) {
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                r => left -= r?,
            }
        }
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => !(v.is_private() || v.is_loopback() || v.is_link_local() || v.is_unspecified() || v.is_broadcast() || v.octets()[0] == 100 && (v.octets()[1] & 0xc0) == 64),
        IpAddr::V6(v) => !(v.is_loopback() || v.is_unspecified() || (v.segments()[0] & 0xfe00) == 0xfc00 || (v.segments()[0] & 0xffc0) == 0xfe80
            || v.to_ipv4_mapped().is_some_and(|m| !is_public(IpAddr::V4(m)))),
    }
}
