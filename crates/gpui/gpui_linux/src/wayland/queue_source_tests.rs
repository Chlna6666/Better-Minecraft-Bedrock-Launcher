use super::queue_source;
use calloop::EventLoop;
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    thread,
    time::Duration,
};
use wayland_client::{Connection, Dispatch, QueueHandle, protocol::wl_callback};

#[derive(Default)]
struct Count(u32);

impl Dispatch<wl_callback::WlCallback, ()> for Count {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.0 += 1;
    }
}

#[test]
fn another_reader_cannot_strand_a_quiet_ui_queue() {
    // A private socketpair speaks only wl_display.sync / callback.done. No
    // desktop, surface, real GPU, timer-based scheduling, or external service.
    let (client, mut server) = UnixStream::pair().unwrap();
    let fake_display = thread::spawn(move || {
        let mut request = [0u8; 12];
        while server.read_exact(&mut request).is_ok() {
            let word = |n: usize| u32::from_ne_bytes(request[n..n + 4].try_into().unwrap());
            assert_eq!((word(0), word(4)), (1, 12 << 16));
            let id = word(8);
            let mut reply = Vec::new();
            for item in [id, 12 << 16, 42, 1, (12 << 16) | 1, id] {
                reply.extend_from_slice(&item.to_ne_bytes());
            }
            server.write_all(&reply).unwrap();
        }
    });
    {
        let c = Connection::from_socket(client).unwrap();
        let ui = c.new_event_queue::<Count>();
        let ui_handle = ui.handle();
        let mut other = c.new_event_queue::<Count>();
        let mut events = EventLoop::try_new().unwrap();
        queue_source::insert(c.clone(), ui, events.handle()).unwrap();
        let mut count = Count::default();
        events.dispatch(Some(Duration::ZERO), &mut count).unwrap();
        for _ in 0..4 {
            let _callback = c.display().sync(&ui_handle, ());
        }
        c.flush().unwrap();
        // The socket is empty after the other queue reads our first four
        // callbacks. No subsequent external event is available to wake us.
        other.roundtrip(&mut Count::default()).unwrap();
        assert_eq!(count.0, 0);
        events.dispatch(Some(Duration::ZERO), &mut count).unwrap();
        assert_eq!(count.0, 4);
        // No duplicates on an otherwise idle dispatch.
        events.dispatch(Some(Duration::ZERO), &mut count).unwrap();
        assert_eq!(count.0, 4);
        drop(events);
        let _late = c.display().sync(&ui_handle, ());
        other.roundtrip(&mut Count::default()).unwrap();
    }
    fake_display.join().unwrap();
}
