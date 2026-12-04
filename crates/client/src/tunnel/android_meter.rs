use std::{io, pin::Pin, sync::{Mutex, atomic::{AtomicU64, Ordering}}, task::{Context, Poll}};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

static DOWN: AtomicU64 = AtomicU64::new(0);
static UP: AtomicU64 = AtomicU64::new(0);
static PROTOCOL: Mutex<&'static str> = Mutex::new("");

pub fn bytes(down: bool) -> u64 {
    if down { &DOWN } else { &UP }.load(Ordering::Relaxed)
}
pub fn protocol() -> &'static str { *PROTOCOL.lock().unwrap_or_else(|e| e.into_inner()) }
pub fn set_protocol(value: &'static str) { *PROTOCOL.lock().unwrap_or_else(|e| e.into_inner()) = value; }

pub(super) struct Meter<D>(pub(super) D);
impl<D: AsyncRead + Unpin> AsyncRead for Meter<D> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.0).poll_read(cx, buf);
        if matches!(result, Poll::Ready(Ok(()))) {
            UP.fetch_add((buf.filled().len() - before) as u64, Ordering::Relaxed);
        }
        result
    }
}
impl<D: AsyncWrite + Unpin> AsyncWrite for Meter<D> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.0).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = result { DOWN.fetch_add(n as u64, Ordering::Relaxed); }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}
static UPDATE_PROXY_PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);

pub fn update_proxy_port() -> u16 {
    UPDATE_PROXY_PORT.load(std::sync::atomic::Ordering::Acquire)
}

pub(crate) fn set_update_proxy_port(port: u16) {
    UPDATE_PROXY_PORT.store(port, std::sync::atomic::Ordering::Release);
}
