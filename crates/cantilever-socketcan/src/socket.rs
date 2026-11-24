//! A raw SocketCAN socket. This is the one place that talks to the kernel
//! directly, and so the one place with `unsafe` in it: each block is a
//! single system call, or reading what one filled in.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cantilever_core::capture::FrameBatch;
use cantilever_core::frame::{FrameKind, MessageKey, flags};
use libc::{c_int, c_void};

use crate::reader::{FrameRx, RxError};

// From linux/can.h.
const CAN_EFF_FLAG: u32 = 0x8000_0000;
const CAN_RTR_FLAG: u32 = 0x4000_0000;
const CAN_ERR_FLAG: u32 = 0x2000_0000;
const CAN_SFF_MASK: u32 = 0x0000_07FF;
const CAN_EFF_MASK: u32 = 0x1FFF_FFFF;
const CAN_ERR_MASK: u32 = 0x1FFF_FFFF;
/// Size of `struct can_frame`: ID, length, three bytes of padding, 8 data bytes.
const CAN_MTU: usize = 16;
/// Size of `struct canfd_frame`: ID, length, flags, two bytes of padding, 64 data bytes.
const CANFD_MTU: usize = 72;
const CANFD_BRS: u8 = 0x01;
const CANFD_ESI: u8 = 0x02;
const CAN_RAW: c_int = 1;
// From linux/can/raw.h.
const SOL_CAN_RAW: c_int = 100 + CAN_RAW;
const CAN_RAW_ERR_FILTER: c_int = 2;
const CAN_RAW_FD_FRAMES: c_int = 5;

/// Most frames taken from the socket before they are handed on, so that a
/// flood of them still arrives in pieces.
const MOST: usize = 1024;

fn now_us() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64)
}

/// Add the frame in `bytes` to `batch`: a `struct can_frame` or a `struct
/// canfd_frame` as a raw socket delivers it, which of the two being told by
/// its size. `sent_here` says the frame was sent by this machine. Returns
/// false for anything else (it is left out).
pub(crate) fn decode(bytes: &[u8], abs_us: u64, sent_here: bool, batch: &mut FrameBatch) -> bool {
    let fd = match bytes.len() {
        CAN_MTU => false,
        CANFD_MTU => true,
        _ => return false,
    };
    let id = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let len = bytes[4];
    let data = &bytes[8..];
    let mut fl = if sent_here { flags::TX } else { 0 };
    if id & CAN_ERR_FLAG != 0 {
        // What kind of error is in the ID, as it is in a candump log.
        batch.push(abs_us, MessageKey::extended(id & CAN_ERR_MASK), FrameKind::Error, fl, len, data);
        return true;
    }
    let extended = id & CAN_EFF_FLAG != 0;
    let key = MessageKey { id: id & if extended { CAN_EFF_MASK } else { CAN_SFF_MASK }, extended, fd };
    if fd {
        if bytes[5] & CANFD_BRS != 0 {
            fl |= flags::BRS;
        }
        if bytes[5] & CANFD_ESI != 0 {
            fl |= flags::ESI;
        }
    }
    // CAN FD has no remote frames.
    let kind = if !fd && id & CAN_RTR_FLAG != 0 { FrameKind::Remote } else { FrameKind::Data };
    batch.push(abs_us, key, kind, fl, len, data);
    true
}

/// Room for one frame of either size, aligned the way the kernel's structs are.
#[repr(C, align(8))]
struct FrameBuf([u8; CANFD_MTU]);

/// A socket that receives every frame of one CAN interface.
pub(crate) struct CanSocket {
    fd: OwnedFd,
    name: CString,
    /// The kernel's count of frames it dropped, as last read, and our own running total of it.
    dropped_seen: u32,
    dropped: u64,
}

impl CanSocket {
    /// Listen on `iface`: classic and CAN FD frames, error frames of every
    /// kind, each with the time the kernel received it. Needs no rights
    /// beyond those of any user; the interface has to exist.
    pub(crate) fn open(iface: &str) -> io::Result<CanSocket> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "not the name of an interface");
        let name = CString::new(iface).map_err(|_| invalid())?;
        if iface.is_empty() || iface.len() >= libc::IF_NAMESIZE {
            return Err(invalid());
        }
        // SAFETY: `name` is a NUL-terminated string that outlives the call.
        let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
        if index == 0 {
            return Err(io::Error::last_os_error());
        }
        Self::listen(index as c_int, name)
    }

    /// A socket bound to the interface with this index (0 is every CAN
    /// interface there is), set up to hear everything.
    fn listen(index: c_int, name: CString) -> io::Result<CanSocket> {
        // SAFETY: plain system call; the result is checked before it is used.
        let raw = unsafe { libc::socket(libc::PF_CAN, libc::SOCK_RAW | libc::SOCK_CLOEXEC, CAN_RAW) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a descriptor we just opened and nobody else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let socket = CanSocket { fd, name, dropped_seen: 0, dropped: 0 };
        // CAN FD frames as well as classic ones; a kernel that does not know them has none.
        let _ = socket.option(SOL_CAN_RAW, CAN_RAW_FD_FRAMES, 1 as c_int);
        socket.option(SOL_CAN_RAW, CAN_RAW_ERR_FILTER, CAN_ERR_MASK)?;
        socket.common_options()?;
        // SAFETY: an all-zero `sockaddr_can` is a valid one; the two fields that matter are set below.
        let mut addr: libc::sockaddr_can = unsafe { std::mem::zeroed() };
        addr.can_family = libc::AF_CAN as libc::sa_family_t;
        addr.can_ifindex = index;
        // SAFETY: `addr` is a `sockaddr_can` of the size passed, alive for the call.
        let bound = unsafe {
            libc::bind(
                socket.fd.as_raw_fd(),
                (&raw const addr).cast::<libc::sockaddr>(),
                size_of::<libc::sockaddr_can>() as libc::socklen_t,
            )
        };
        if bound < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(socket)
    }

    /// Options that any datagram socket takes: time stamps from the kernel,
    /// a count of what it had to drop, and room for a burst.
    fn common_options(&self) -> io::Result<()> {
        self.option(libc::SOL_SOCKET, libc::SO_TIMESTAMP, 1 as c_int)?;
        let _ = self.option(libc::SOL_SOCKET, libc::SO_RXQ_OVFL, 1 as c_int);
        let _ = self.option(libc::SOL_SOCKET, libc::SO_RCVBUF, (1 << 21) as c_int);
        Ok(())
    }

    fn option<T: Copy>(&self, level: c_int, name: c_int, value: T) -> io::Result<()> {
        // SAFETY: `value` lives for the call and its size is the one passed.
        let rc = unsafe {
            libc::setsockopt(
                self.fd.as_raw_fd(),
                level,
                name,
                (&raw const value).cast::<c_void>(),
                size_of::<T>() as libc::socklen_t,
            )
        };
        if rc < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// Wait up to `wait` for frames, then add those that are there to
    /// `batch` without waiting any further.
    pub(crate) fn read(&mut self, wait: Duration, batch: &mut FrameBatch) -> io::Result<()> {
        self.read_some(wait, batch, MOST)
    }

    /// [`read`](Self::read), taking at most `most` frames.
    fn read_some(&mut self, wait: Duration, batch: &mut FrameBatch, most: usize) -> io::Result<()> {
        let mut poll = libc::pollfd { fd: self.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: `poll` is one valid `pollfd`, as the count says.
        let ready = unsafe { libc::poll(&mut poll, 1, wait.as_millis().min(c_int::MAX as u128) as c_int) };
        if ready < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::Interrupted { Ok(()) } else { Err(e) };
        }
        if ready == 0 {
            return Ok(());
        }
        for _ in 0..most {
            let mut frame = FrameBuf([0; CANFD_MTU]);
            // Aligned for the headers the kernel writes into it.
            let mut control = [0u64; 16];
            let mut iov = libc::iovec { iov_base: frame.0.as_mut_ptr().cast::<c_void>(), iov_len: CANFD_MTU };
            // SAFETY: an all-zero `msghdr` is a valid one: no address, no buffers.
            let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = control.as_mut_ptr().cast::<c_void>();
            msg.msg_controllen = size_of_val(&control) as _;
            // SAFETY: `msg` points at `iov` and `control`, which outlive the call and have the sizes given.
            let n = unsafe { libc::recvmsg(self.fd.as_raw_fd(), &mut msg, libc::MSG_DONTWAIT) };
            if n < 0 {
                let e = io::Error::last_os_error();
                match e.kind() {
                    io::ErrorKind::WouldBlock => break,
                    io::ErrorKind::Interrupted => continue,
                    _ => return Err(e),
                }
            }
            if n == 0 {
                // Not something a CAN socket does; never spin on it.
                break;
            }
            let mut abs_us = None;
            // SAFETY: the kernel filled in `msg`; the macros walk the control
            // messages within `msg_controllen`, and each payload is only read
            // as far as its header says it reaches.
            unsafe {
                let mut header = libc::CMSG_FIRSTHDR(&msg);
                while !header.is_null() {
                    let data = libc::CMSG_DATA(header);
                    let len = ((*header).cmsg_len as usize).saturating_sub(data as usize - header as usize);
                    if (*header).cmsg_level == libc::SOL_SOCKET {
                        match (*header).cmsg_type {
                            // Seconds and microseconds, in the width this system counts time in.
                            libc::SCM_TIMESTAMP if len >= 16 => {
                                let secs = data.cast::<i64>().read_unaligned();
                                let micros = data.add(8).cast::<i64>().read_unaligned();
                                abs_us = Some(secs.max(0) as u64 * 1_000_000 + micros.clamp(0, 999_999) as u64);
                            }
                            libc::SCM_TIMESTAMP if len >= 8 => {
                                let secs = data.cast::<i32>().read_unaligned();
                                let micros = data.add(4).cast::<i32>().read_unaligned();
                                abs_us = Some(secs.max(0) as u64 * 1_000_000 + micros.clamp(0, 999_999) as u64);
                            }
                            libc::SO_RXQ_OVFL if len >= 4 => {
                                let total = data.cast::<u32>().read_unaligned();
                                self.dropped += total.wrapping_sub(self.dropped_seen) as u64;
                                self.dropped_seen = total;
                            }
                            _ => {}
                        }
                    }
                    header = libc::CMSG_NXTHDR(&msg, header);
                }
            }
            // A frame this machine sent comes back marked like one that was not routed.
            let sent_here = msg.msg_flags & libc::MSG_DONTROUTE != 0;
            let size = (n as usize).min(CANFD_MTU);
            decode(&frame.0[..size], abs_us.unwrap_or_else(now_us), sent_here, batch);
        }
        Ok(())
    }

    /// Whether the interface is up, as far as can be told.
    fn interface_is_up(&self) -> bool {
        // SAFETY: an all-zero `ifreq` is a valid one; the name is copied in
        // below with its terminating NUL, and it was checked to fit.
        let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
        for (to, from) in request.ifr_name.iter_mut().zip(self.name.as_bytes_with_nul()) {
            *to = *from as libc::c_char;
        }
        // SAFETY: the request is the one SIOCGIFFLAGS takes, alive for the call.
        let rc = unsafe { libc::ioctl(self.fd.as_raw_fd(), libc::SIOCGIFFLAGS as _, &mut request) };
        // SAFETY: on success the kernel filled in the flags member of the union.
        rc == 0 && unsafe { request.ifr_ifru.ifru_flags } as c_int & libc::IFF_UP != 0
    }
}

impl FrameRx for CanSocket {
    fn receive(&mut self, wait: Duration, batch: &mut FrameBatch) -> Result<(), RxError> {
        self.read(wait, batch).map_err(|e| match e.raw_os_error() {
            // The interface was taken down; the socket stays bound and hears it again when it is back.
            Some(libc::ENETDOWN) => RxError::Down,
            Some(libc::ENODEV) | Some(libc::ENXIO) => RxError::Gone("the interface is gone (was it unplugged?)".into()),
            _ => RxError::Gone(e.to_string()),
        })
    }

    fn dropped(&self) -> u64 {
        self.dropped
    }

    fn is_up(&self) -> bool {
        self.interface_is_up()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixDatagram;

    fn classic(id: u32, len: u8, data: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0u8; CAN_MTU];
        bytes[..4].copy_from_slice(&id.to_ne_bytes());
        bytes[4] = len;
        bytes[8..8 + data.len()].copy_from_slice(data);
        bytes
    }

    fn fd_frame(id: u32, flags: u8, data: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0u8; CANFD_MTU];
        bytes[..4].copy_from_slice(&id.to_ne_bytes());
        bytes[4] = data.len() as u8;
        bytes[5] = flags;
        bytes[8..8 + data.len()].copy_from_slice(data);
        bytes
    }

    /// The frames of a batch as candump would log them, without the time.
    fn logged(batch: &FrameBatch) -> Vec<String> {
        batch
            .iter()
            .map(|f| {
                let mut line = String::new();
                f.write_log_line("can0", &mut line);
                line.split_once(") can0 ").unwrap().1.trim_end().to_string()
            })
            .collect()
    }

    #[test]
    fn frames_are_decoded_like_candump_reads_them() {
        let mut batch = FrameBatch::new();
        let frames = [
            (classic(0x123, 4, &[0xDE, 0xAD, 0xBE, 0xEF]), false),
            (classic(0x18FE_F100 | CAN_EFF_FLAG, 8, &[1, 2, 3, 4, 5, 6, 7, 8]), false),
            // An extended ID that would fit in 11 bits is still extended.
            (classic(0x7FF | CAN_EFF_FLAG, 0, &[]), true),
            (classic(0x123 | CAN_RTR_FLAG, 4, &[]), false),
            (classic(0x080 | CAN_ERR_FLAG, 8, &[0, 0, 4, 0, 0, 0, 0, 0]), false),
            (fd_frame(0x123, CANFD_BRS, &[0xAA; 12]), false),
            (fd_frame(0x1ABC_DEF0 | CAN_EFF_FLAG, CANFD_BRS | CANFD_ESI, &[]), true),
            // A length the frame cannot have is cut to what it can.
            (classic(0x7, 15, &[9; 8]), false),
            // Garbage in the bits that are not part of the ID.
            (classic(0xFFFF_F800 & !(CAN_EFF_FLAG | CAN_RTR_FLAG | CAN_ERR_FLAG) | 0x055, 1, &[1]), false),
        ];
        for (bytes, sent_here) in &frames {
            assert!(decode(bytes, 1_700_000_000_000_000, *sent_here, &mut batch));
        }
        assert_eq!(
            logged(&batch),
            vec![
                "123#DEADBEEF",
                "18FEF100#0102030405060708",
                "000007FF# T",
                "123#R4",
                "20000080#0000040000000000",
                "123##1AAAAAAAAAAAAAAAAAAAAAAAA",
                "1ABCDEF0##3 T",
                "007#0909090909090909",
                "055#01",
            ]
        );
        assert!(batch.iter().all(|f| f.abs_us == 1_700_000_000_000_000));
        // Neither kind of frame: left out.
        for size in [0, 8, 15, 17, 71, 73, 2060] {
            assert!(!decode(&vec![0; size], 0, false, &mut batch));
        }
        assert_eq!(batch.len(), frames.len());
    }

    /// A socket that is fed by hand: datagrams have boundaries and time
    /// stamps like CAN frames, and anyone may open a pair of them.
    fn fed() -> (CanSocket, UnixDatagram) {
        let (ours, theirs) = UnixDatagram::pair().unwrap();
        let socket =
            CanSocket { fd: OwnedFd::from(ours), name: CString::new("lo").unwrap(), dropped_seen: 0, dropped: 0 };
        socket.common_options().unwrap();
        (socket, theirs)
    }

    #[test]
    fn what_arrives_is_read_with_the_time_it_arrived() {
        let (mut socket, feed) = fed();
        let mut batch = FrameBatch::new();
        // Nothing there: back after the wait, empty-handed.
        let started = std::time::Instant::now();
        socket.read(Duration::from_millis(30), &mut batch).unwrap();
        assert!(batch.is_empty() && started.elapsed() >= Duration::from_millis(25));

        let before = now_us();
        feed.send(&classic(0x100, 2, &[1, 2])).unwrap();
        feed.send(&fd_frame(0x200, 0, &[7; 20])).unwrap();
        feed.send(&[0u8; 5]).unwrap();
        feed.send(&classic(0x100 | CAN_RTR_FLAG, 0, &[])).unwrap();
        let started = std::time::Instant::now();
        socket.read(Duration::from_secs(5), &mut batch).unwrap();
        assert!(started.elapsed() < Duration::from_secs(4), "what is there is handed over at once");
        assert_eq!(logged(&batch), vec!["100#0102", &format!("200##0{}", "07".repeat(20)), "100#R"]);
        // Stamped by the kernel on arrival: in order, and from just now.
        let stamps: Vec<u64> = batch.iter().map(|f| f.abs_us).collect();
        assert!(stamps.windows(2).all(|w| w[0] <= w[1]), "{stamps:?}");
        assert!(stamps[0] + 1_000_000 >= before && stamps[2] <= now_us() + 1_000_000, "{stamps:?} around {before}");
        assert_eq!(socket.dropped(), 0);

        // A flood is taken in pieces, in order.
        batch.clear();
        for i in 0..10u32 {
            feed.send(&classic(i, 1, &[i as u8])).unwrap();
        }
        for taken in [4, 8, 10, 10] {
            socket.read_some(Duration::from_millis(20), &mut batch, 4).unwrap();
            assert_eq!(batch.len(), taken);
        }
        assert_eq!(batch.iter().map(|f| f.key.id).collect::<Vec<_>>(), (0..10).collect::<Vec<_>>());
        // The other end going away is not an error of ours: there is just nothing more.
        drop(feed);
        batch.clear();
        socket.read(Duration::from_millis(10), &mut batch).unwrap();
        assert!(batch.is_empty());
    }

    #[test]
    fn listening_takes_no_rights() {
        // Bound to every CAN interface, of which there may be none: the kernel
        // takes the socket, its options and its address as they are made here.
        let mut socket = match CanSocket::listen(0, CString::new("any").unwrap()) {
            Ok(socket) => socket,
            // A kernel without CAN has no such sockets; nothing to check there.
            Err(e) if matches!(e.raw_os_error(), Some(libc::EAFNOSUPPORT | libc::EPROTONOSUPPORT)) => return,
            Err(e) => panic!("{e}"),
        };
        let mut batch = FrameBatch::new();
        let heard = socket.receive(Duration::from_millis(5), &mut batch);
        assert!(heard.is_ok(), "a quiet bus is not an error");
        assert_eq!(socket.dropped(), 0);
    }

    #[test]
    fn an_interface_that_is_not_there_cannot_be_opened() {
        for name in ["", "no-such-can9", "a-name-much-too-long-for-an-interface", "nul\0inside"] {
            assert!(CanSocket::open(name).is_err(), "{name:?}");
        }
        // The loopback interface exists, but it is not a CAN interface.
        assert!(CanSocket::open("lo").is_err());
        let (socket, _feed) = fed();
        assert!(socket.is_up(), "lo is up");
    }
}
