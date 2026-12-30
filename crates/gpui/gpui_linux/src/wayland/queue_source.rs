//! A Wayland connection can be read by the UI, WSI, or presentation thread.
//! Socket readability cannot wake an event queue after another reader has
//! already routed its messages. Wake the owning calloop for the Rust queue too.

use anyhow::{Result, anyhow};
use calloop::{
    Dispatcher, LoopHandle,
    ping::{Ping, make_ping},
};
use calloop_wayland_source::WaylandSource;
use std::{
    sync::{Arc, Weak},
    task::{Context, Poll, Wake, Waker},
};
use wayland_client::{Connection, DispatchError, EventQueue};

struct QueueWake(Weak<Ping>);

impl Wake for QueueWake {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if let Some(ping) = self.0.upgrade() {
            ping.ping();
        }
    }
}

fn drain<D: 'static>(
    queue: &mut EventQueue<D>,
    state: &mut D,
    waker: &Waker,
) -> Result<usize, DispatchError> {
    // This drains pending messages and atomically installs a one-shot Waker.
    // It never blocks. Events arriving during the drain are not lost or
    // individually pinged; the queue takes the Waker only on the first one.
    match queue.poll_dispatch_pending(&mut Context::from_waker(waker), state) {
        Poll::Pending => Ok(0),
        Poll::Ready(Err(error)) => Err(error),
        Poll::Ready(Ok(never)) => match never {},
    }
}

pub(super) fn insert<D: 'static>(
    connection: Connection,
    queue: EventQueue<D>,
    handle: LoopHandle<'static, D>,
) -> Result<()> {
    let (ping, source) = make_ping()?;
    let ping = Arc::new(ping);
    let waker = Waker::from(Arc::new(QueueWake(Arc::downgrade(&ping))));
    let native_waker = waker.clone();
    let dispatcher = Dispatcher::new(
        WaylandSource::new(connection, queue),
        move |_, queue, state| drain(queue, state, &native_waker),
    );
    let token = handle.register_dispatcher(dispatcher.clone())?;

    // Register the Waker even if the very first configure has already arrived.
    // No periodic wakeups: after this, only native I/O or queued work can wake us.
    ping.ping();
    if let Err(error) = handle.insert_source(source, move |_, _, state| {
        // This source owns the strong reference. Late wakeups after its removal
        // cannot keep the eventfd alive or call an old dispatcher.
        let _live = &ping;
        if let Err(error) = drain(dispatcher.as_source_mut().queue(), state, &waker) {
            log::error!("failed to dispatch queued Wayland events: {error}");
        }
    }) {
        handle.remove(token);
        return Err(anyhow!("failed to register Wayland queue wake: {error}"));
    }
    Ok(())
}
