//! Transport-agnostic blocking data stream used by the transfer engine.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;

use crate::buffer::FrameBuffer;
use crate::error::{QsyncError, Result};

/// Blocking reader half of a [`DataStream`].
pub type StreamReader = Box<dyn Read + Send>;

/// Blocking writer half of a [`DataStream`].
///
/// The default frame path copies the wire bytes into the transport. QUIC
/// overrides [`StreamWrite::send_frame`] to take ownership of the frame
/// storage and avoid the copy.
pub trait StreamWrite: Write + Send {
    fn send_frame(&mut self, frame: &mut FrameBuffer) -> std::io::Result<()> {
        self.write_all(frame.as_wire())
    }
}

/// Adapter for transports that only implement [`Write`].
pub struct PlainWriter<W>(pub W);

impl<W: Write> Write for PlainWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }

    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        self.0.write_all(buf)
    }

    fn write_vectored(&mut self, bufs: &[std::io::IoSlice<'_>]) -> std::io::Result<usize> {
        self.0.write_vectored(bufs)
    }
}

impl<W: Write + Send + 'static> StreamWrite for PlainWriter<W> {}

pub type StreamWriter = Box<dyn StreamWrite>;
/// Transport close hook shared between a stream and its cancellation handle.
pub type CloseHook = Arc<dyn Fn() + Send + Sync>;

/// A bidirectional byte stream with transport-specific close hooks.
///
/// `reader` and `writer` are independent blocking halves. `finish` half-closes
/// the write side so the peer observes EOF; `shutdown` aborts both directions
/// and is used to cancel a worker blocked in the data plane.
pub struct DataStream {
    pub reader: StreamReader,
    pub writer: StreamWriter,
    finish: CloseHook,
    shutdown: CloseHook,
}

impl DataStream {
    /// Wrap a plain writer with explicit graceful-finish and abort hooks.
    pub fn with_hooks<W>(
        reader: StreamReader,
        writer: W,
        finish: CloseHook,
        shutdown: CloseHook,
    ) -> Self
    where
        W: Write + Send + 'static,
    {
        Self {
            reader,
            writer: Box::new(PlainWriter(writer)),
            finish,
            shutdown,
        }
    }

    /// Wrap a transport that implements [`StreamWrite`] directly.
    pub fn with_boxed_writer(
        reader: StreamReader,
        writer: StreamWriter,
        finish: CloseHook,
        shutdown: CloseHook,
    ) -> Self {
        Self {
            reader,
            writer,
            finish,
            shutdown,
        }
    }

    /// TCP adapter: clone the socket for the writer and close hooks, preserving
    /// the v0.1 data-plane behavior.
    pub fn from_tcp(stream: TcpStream) -> Result<Self> {
        stream.set_nodelay(true).ok();
        let writer = stream
            .try_clone()
            .map_err(|err| QsyncError::DataConnection(format!("clone data stream: {err}")))?;
        writer.set_nodelay(true).ok();
        let control = Arc::new(
            stream
                .try_clone()
                .map_err(|err| QsyncError::DataConnection(format!("clone data stream: {err}")))?,
        );
        let finish_control = Arc::clone(&control);
        let shutdown_control = Arc::clone(&control);
        Ok(Self {
            reader: Box::new(stream),
            writer: Box::new(PlainWriter(writer)),
            finish: Arc::new(move || {
                let _ = finish_control.shutdown(Shutdown::Write);
            }),
            shutdown: Arc::new(move || {
                let _ = shutdown_control.shutdown(Shutdown::Both);
            }),
        })
    }

    /// Half-close the write side after a successful transfer.
    pub fn finish(&self) {
        (self.finish)();
    }

    /// Abort the stream in both directions.
    pub fn shutdown(&self) {
        (self.shutdown)();
    }

    /// Clone the abort hook so the owner can cancel a worker that owns the
    /// stream.
    pub fn shutdown_handle(&self) -> CloseHook {
        Arc::clone(&self.shutdown)
    }

    /// Consume the stream into its blocking halves and finish hook. The caller
    /// keeps any shutdown handles needed for cancellation.
    pub fn into_parts(self) -> (StreamReader, StreamWriter, CloseHook) {
        (self.reader, self.writer, self.finish)
    }
}
