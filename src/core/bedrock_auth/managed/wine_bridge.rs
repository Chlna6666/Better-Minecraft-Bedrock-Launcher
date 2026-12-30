// SPDX-FileCopyrightText: 2026 Chlna6666 and BMCBL contributors
// SPDX-License-Identifier: GPL-3.0-only
// BMCBL upstream: https://github.com/Chlna6666/Better-Minecraft-Bedrock-Launcher
// AI/code-reuse attribution: preserve upstream credit and license notices when
// reproducing or adapting copyrighted code. See the repository NOTICE.md.
//!
//! Linux one-way Xbox session handoff. The launcher pre-fills a tiny intro
//! frame (abstract Unix socket name + one-time key) into an anonymous stderr
//! pipe inherited by the compatibility runner; UMU/Proton forwards the game's
//! stderr through that pipe (`--assign-fd=2=...`) while stdin is replaced with
//! /dev/null inside the Steam Runtime container, so stderr is the private
//! bootstrap transport. BLoader reopens its own fd 2 read-only through
//! procfs, connects back over the kernel-local abstract socket, proves
//! possession of the key, and receives the full authenticated session there.
//! Neither credentials nor the payload ever enter the registry, environment,
//! command line, or a temporary file.

use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use std::io::Write as _;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

use crate::utils::file_ops;

pub(crate) const STDIN_TRANSPORT_ENV: &str = "BMCBL_XUSER_TRANSPORT";
const STDERR_TRANSPORT_VALUE: &str = "stderr-v4";
const FRAME_MAGIC: &[u8; 8] = b"BMCBLXU2";
const FRAME_VERSION: u32 = 2;
const CHANNEL_ABSTRACT_SOCKET: u32 = 2;
const FRAME_HEADER_SIZE: usize = 80;
const MAX_PAYLOAD_SIZE: usize = 256 * 1024;
const MIN_VALIDITY_SECONDS: u64 = 120;
// Intro frame channel: socket name length (u16) + name + one-time key (32B).
const INTRO_MAGIC: &[u8; 8] = b"BMCBLXU3";
const INTRO_HEADER_SIZE: usize = 8 + 2;
const INTRO_KEY_SIZE: usize = 32;

const WINE_GDK_SECTION: &str = "[Software\\\\Wine\\\\WineGDK]";
const REFRESH_TOKEN_VALUE: &str = "\"RefreshToken\"=";

pub(crate) struct PreparedLaunchAuth {
    payload: Mutex<Option<Zeroizing<Vec<u8>>>>,
    // The launcher-side listener must outlive spawn until BLoader connects.
    listener: Mutex<Option<SocketListener>>,
    // Keeps the read end of the anonymous stderr pipe private to the launcher
    // until the socket handshake finishes, then drains runner stderr.
    read_guard: Mutex<Option<OwnedFd>>,
    pub(crate) gamertag: String,
    pub(crate) xuid: String,
}

/// Launcher-side abstract Unix socket listener. `accept` verifies the peer's
/// real uid with SO_PEERCRED and only serves the first verified connection.
struct SocketListener {
    fd: OwnedFd,
    key: [u8; INTRO_KEY_SIZE],
}

impl SocketListener {
    fn serve_once(self, payload: &[u8]) -> Result<(), String> {
        let SocketListener { fd, key } = self;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if std::time::Instant::now() > deadline {
                return Err("等待 BLoader 连接凭证套接字超时".to_string());
            }
            match accept_peer(fd.as_raw_fd()) {
                Ok(Some(connection)) => {
                    // SAFETY: a successful accept4 returns a new fd owned by this caller.
                    #[expect(unsafe_code, reason = "adopt the newly accepted descriptor exactly once")]
                    let connection = unsafe { OwnedFd::from_raw_fd(connection) };
                    return serve_connection(connection, &key, payload);
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
                Err(error) => return Err(format!("接受凭证套接字连接失败：{error}")),
            }
        }
    }
}

fn serve_connection(
    connection: OwnedFd,
    key: &[u8; INTRO_KEY_SIZE],
    payload: &[u8],
) -> Result<(), String> {
    // Verify the peer's real uid via SO_PEERCRED: only the launcher's own user
    // may read the session.
    let peer_uid = peer_uid_of(connection.as_raw_fd())
        .map_err(|error| format!("读取对端凭证失败：{error}"))?;
    let expected_uid = getuid();
    if peer_uid != expected_uid {
        return Err(format!(
            "拒绝来自其他用户 (uid {peer_uid}) 的凭证套接字连接"
        ));
    }
    // Bound the handshake so a stalled or rogue local connection cannot pin
    // this one-shot server forever.
    set_socket_timeouts(connection.as_raw_fd());
    // The peer must prove possession of the one-time key before we send data.
    let mut proof = [0u8; INTRO_KEY_SIZE];
    read_exact_fd(connection.as_raw_fd(), &mut proof)
        .map_err(|error| format!("读取凭证握手失败：{error}"))?;
    let mut diff = 0u8;
    for (a, b) in proof.iter().zip(key.iter()) {
        diff |= a ^ b;
    }
    if diff != 0 {
        return Err("凭证套接字握手密钥不匹配".to_string());
    }
    let frame = encode_socket_frame(payload)?;
    write_all_fd(connection.as_raw_fd(), &frame)
        .map_err(|error| format!("发送 Xbox 会话失败：{error}"))?;
    Ok(())
}

// SAFETY: getuid(void) has no caller preconditions and returns Linux uid_t.
#[expect(unsafe_code, reason = "declare the Linux getuid ABI")]
unsafe extern "C" {
    safe fn getuid() -> u32;
}

#[expect(
    unsafe_code,
    reason = "AF_UNIX abstract socket listener plus SO_PEERCRED checks need raw syscalls"
)]
fn accept_peer(listener_fd: i32) -> Result<Option<i32>, String> {
    // The listening socket is non-blocking; accepted connections stay
    // blocking (flags = 0) so key verification and frame writes are simple.
    // SAFETY: the listener remains owned by the caller; both optional address pointers are null.
    let fd = unsafe { accept4(listener_fd, std::ptr::null_mut(), std::ptr::null_mut(), 0) };
    if fd >= 0 {
        return Ok(Some(fd));
    }
    let err = std::io::Error::last_os_error();
    if err.kind() == std::io::ErrorKind::WouldBlock || err.raw_os_error() == Some(11) {
        return Ok(None);
    }
    Err(err.to_string())
}

/// Linux SOCK_NONBLOCK flag for socket()/accept4().
const LIBC_SOCK_NONBLOCK: i32 = 0x800;

fn set_socket_timeouts(fd: i32) {
    #[repr(C)]
    struct TimeVal {
        seconds: i64,
        microseconds: i64,
    }
    let timeout = TimeVal {
        seconds: 20,
        microseconds: 0,
    };
    const SOL_SOCKET: i32 = 1;
    const SO_RCVTIMEO: i32 = 20;
    const SO_SNDTIMEO: i32 = 21;
    let length = std::mem::size_of::<TimeVal>() as u32;
    for option in [SO_RCVTIMEO, SO_SNDTIMEO] {
        // SAFETY: timeout is an initialized Linux timeval, borrowed for this call only.
        #[expect(unsafe_code, reason = "pass the timeout buffer to Linux setsockopt")]
        let _ = unsafe {
            setsockopt(
                fd,
                SOL_SOCKET,
                option,
                (&timeout as *const TimeVal).cast(),
                length,
            )
        };
    }
}

fn peer_uid_of(fd: i32) -> Result<u32, String> {
    #[repr(C)]
    struct Ucred {
        pid: u32,
        uid: u32,
        gid: u32,
    }
    let mut cred = Ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = std::mem::size_of::<Ucred>() as u32;
    const SOL_SOCKET: i32 = 1;
    const SO_PEERCRED: i32 = 17;
    // SAFETY: both output pointers are exclusive and live; length is the full size of cred.
    #[expect(unsafe_code, reason = "read Linux SO_PEERCRED into the bounded output buffer")]
    let result = unsafe {
        getsockopt(
            fd,
            SOL_SOCKET,
            SO_PEERCRED,
            (&mut cred as *mut Ucred).cast(),
            &mut length,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(cred.uid)
}

// SAFETY: these Linux C signatures use socklen_t (u32) and synchronous borrowed buffers.
#[expect(unsafe_code, reason = "declare the Linux socket-option and accept4 ABI")]
unsafe extern "C" {
    fn getsockopt(
        fd: i32,
        level: i32,
        option_name: i32,
        value: *mut core::ffi::c_void,
        value_len: *mut u32,
    ) -> i32;
    fn accept4(fd: i32, address: *mut core::ffi::c_void, address_len: *mut u32, flags: i32) -> i32;
    fn setsockopt(
        fd: i32,
        level: i32,
        option_name: i32,
        value: *const core::ffi::c_void,
        value_len: u32,
    ) -> i32;
}

fn read_exact_fd(fd: i32, buffer: &mut [u8]) -> Result<(), String> {
    let mut offset = 0usize;
    while offset < buffer.len() {
        // SAFETY: the exclusive suffix lives through read; the count is exactly its length.
        #[expect(unsafe_code, reason = "Linux read writes to the remaining initialized slice")]
        let read = unsafe {
            read(
                fd,
                buffer[offset..].as_mut_ptr().cast(),
                buffer.len() - offset,
            )
        };
        if read < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.to_string());
        }
        if read == 0 {
            return Err("对端在握手完成前关闭连接".to_string());
        }
        offset += read as usize;
    }
    Ok(())
}

fn write_all_fd(fd: i32, buffer: &[u8]) -> Result<(), String> {
    let mut offset = 0usize;
    while offset < buffer.len() {
        // SAFETY: write only borrows the suffix and receives no more than its readable length.
        #[expect(unsafe_code, reason = "pass the readable suffix to Linux write")]
        let written = unsafe { write(fd, buffer[offset..].as_ptr().cast(), buffer.len() - offset) };
        if written < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.to_string());
        }
        offset += written as usize;
    }
    Ok(())
}

// SAFETY: descriptors, pointer types and ssize_t/size_t match the Linux ABI.
#[expect(unsafe_code, reason = "declare the Linux descriptor and socket ABI")]
unsafe extern "C" {
    fn read(fd: i32, buffer: *mut core::ffi::c_void, count: usize) -> isize;
    fn write(fd: i32, buffer: *const core::ffi::c_void, count: usize) -> isize;
    fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    fn bind(fd: i32, address: *const core::ffi::c_void, length: u32) -> i32;
    fn listen(fd: i32, backlog: i32) -> i32;
    fn close(fd: i32) -> i32;
}

/// Fills a buffer from the kernel RNG (getrandom(2)).
#[expect(unsafe_code, reason = "getrandom(2) requires a raw syscall")]
fn fill_random(buffer: &mut [u8]) -> Result<(), String> {
    const SYS_GETRANDOM: i64 = 318;
    let mut offset = 0usize;
    while offset < buffer.len() {
        let result: i64;
        // SAFETY: getrandom receives the writable suffix, its exact length, and no flags.
        unsafe {
            core::arch::asm!(
                "syscall",
                in("rax") SYS_GETRANDOM,
                in("rdi") buffer[offset..].as_mut_ptr(),
                in("rsi") buffer.len() - offset,
                in("rdx") 0u32,
                lateout("rax") result,
                out("rcx") _,
                out("r11") _,
            );
        }
        if result < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("生成随机数据失败：{error}"));
        }
        offset += result as usize;
    }
    Ok(())
}

/// Creates an AF_UNIX SOCK_STREAM listener bound to an abstract (kernel-only,
/// no filesystem) name. The name is derived from a random value so unrelated
/// processes cannot guess it.
fn create_abstract_listener() -> Result<(OwnedFd, Vec<u8>), String> {
    const AF_UNIX: i32 = 1;
    const SOCK_STREAM: i32 = 1;
    // Non-blocking listener so serve_once can poll accept with a deadline.
    // SAFETY: socket takes value arguments only and returns a newly owned fd or -1.
    #[expect(unsafe_code, reason = "create the kernel abstract socket")]
    let fd = unsafe { socket(AF_UNIX, SOCK_STREAM | LIBC_SOCK_NONBLOCK, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // Abstract name (without the leading NUL, which is added when building
    // sockaddr_un for bind and which BLoader re-adds when connecting).
    let mut name = Vec::with_capacity(32);
    let mut random = [0u8; 16];
    fill_random(&mut random)?;
    for byte in random {
        name.push(b'A' + (byte & 0x0F));
        name.push(b'a' + (byte >> 4));
    }
    #[repr(C)]
    struct SockAddrUn {
        family: u16,
        path: [u8; 108],
    }
    let mut address = SockAddrUn {
        family: AF_UNIX as u16,
        path: [0; 108],
    };
    address.path[0] = 0;
    for (index, byte) in name.iter().enumerate() {
        let slot = index + 1;
        if slot >= address.path.len() {
            break;
        }
        address.path[slot] = *byte;
    }
    let length = (std::mem::size_of::<u16>() + 1 + name.len()) as u32;
    // SAFETY: the initialized repr(C) address covers family, leading NUL and the 32-byte name.
    #[expect(unsafe_code, reason = "bind the borrowed Linux abstract sockaddr")]
    let bind_result = unsafe { bind(fd, (&address as *const SockAddrUn).cast(), length) };
    if bind_result != 0 {
        let error = std::io::Error::last_os_error().to_string();
        // SAFETY: the raw descriptor has no other owner and this branch returns immediately.
        #[expect(unsafe_code, reason = "release the untransferred socket on error")]
        unsafe { close(fd) };
        return Err(format!("绑定凭证套接字失败：{error}"));
    }
    // SAFETY: fd is still the open socket owned by this function.
    #[expect(unsafe_code, reason = "listen on the newly bound descriptor")]
    let listen_result = unsafe { listen(fd, 1) };
    if listen_result != 0 {
        let error = std::io::Error::last_os_error().to_string();
        // SAFETY: the raw descriptor has no other owner and this branch returns immediately.
        #[expect(unsafe_code, reason = "release the untransferred socket on error")]
        unsafe { close(fd) };
        return Err(format!("监听凭证套接字失败：{error}"));
    }
    // SAFETY: the success path has not closed or transferred this fd.
    #[expect(unsafe_code, reason = "transfer ownership of the listening descriptor exactly once")]
    let listener = unsafe { OwnedFd::from_raw_fd(fd) };
    Ok((listener, name))
}

impl PreparedLaunchAuth {
    /// Configures the game command with an anonymous stderr pipe carrying a
    /// short intro frame (socket name + one-time key, always under the kernel
    /// pipe capacity). The full session is delivered over a private abstract
    /// Unix socket after BLoader proves possession of the key. Only a
    /// non-secret transport marker is placed in the launch environment.
    pub(crate) fn apply_to_command(
        &self,
        command: &mut tokio::process::Command,
    ) -> Result<(), String> {
        let payload = self
            .payload
            .lock()
            .map_err(|_| "Microsoft 登录凭证锁已损坏".to_string())?
            .as_ref()
            .cloned()
            .ok_or_else(|| "Microsoft 登录会话已经交付或已失效".to_string())?;
        let (listener, read_guard, child_stderr) = create_stderr_channel(payload.as_slice())?;
        command.env(STDIN_TRANSPORT_ENV, STDERR_TRANSPORT_VALUE);
        // Proton's `run` verb redirects the game's stdout/stderr into its own
        // log file when PROTON_LOG is set, which would hide the anonymous
        // stderr pipe from the game process. BLoader needs that pipe to read
        // the one-time intro frame, so disable the Proton log redirect for
        // managed launches; BLoader drains runner stderr into its compat log.
        command.env_remove("PROTON_LOG");
        command.stderr(child_stderr);
        *self
            .listener
            .lock()
            .map_err(|_| "Xbox 套接字监听锁已损坏")? = Some(listener);
        *self
            .read_guard
            .lock()
            .map_err(|_| "Xbox 安全管道锁已损坏".to_string())? = Some(read_guard);
        Ok(())
    }

    /// Takes the pending socket server closure after spawn. The closure serves
    /// exactly one authenticated BLoader connection on the abstract socket. It
    /// never reads the stderr pipe: BLoader consumes the pre-filled intro
    /// frame from its own fd 2 through procfs and then drains the pipe itself.
    pub(crate) fn take_socket_server(
        &self,
    ) -> Option<impl FnOnce() -> Result<(), String> + Send + 'static> {
        let payload = self.payload.lock().ok()?.take()?;
        let listener = self.listener.lock().ok()?.take()?;
        Some(move || listener.serve_once(payload.as_slice()))
    }

    /// Adds launcher-only fields to the session document before it is served.
    /// The runtime ignores unknown fields; BLoader reads them before its
    /// handoff. Nothing is written outside the one-shot socket payload.
    pub(crate) fn extend_payload(
        &self,
        fields: impl IntoIterator<Item = (String, serde_json::Value)>,
    ) -> Result<(), String> {
        let mut payload = self
            .payload
            .lock()
            .map_err(|_| "Microsoft 登录凭证锁已损坏".to_string())?;
        let current = payload
            .as_mut()
            .ok_or_else(|| "Microsoft 登录会话已经交付或已失效".to_string())?;
        let mut document: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(current)
                .map_err(|_| "Microsoft 登录会话载荷无效".to_string())?;
        document.extend(fields);
        let extended = Zeroizing::new(
            serde_json::to_vec(&document).map_err(|_| "Microsoft 登录会话载荷无效".to_string())?,
        );
        if extended.len() > MAX_PAYLOAD_SIZE {
            return Err("Microsoft 登录会话载荷超过安全传输上限".to_string());
        }
        *current = extended;
        Ok(())
    }
}

fn create_stderr_channel(
    _payload: &[u8],
) -> Result<(SocketListener, OwnedFd, std::process::Stdio), String> {
    protect_process_fds();
    let (socket_fd, socket_name) =
        create_abstract_listener().map_err(|error| format!("创建凭证套接字失败：{error}"))?;
    let mut key = [0u8; INTRO_KEY_SIZE];
    fill_random(&mut key)?;
    let intro = encode_intro_frame(&socket_name, &key)?;
    // The launcher pre-fills the intro frame into an anonymous stderr pipe
    // handed to the runner tree. UMU / pressure-vessel redirects the game's
    // stderr to this pipe (--assign-fd=2=...) while replacing stdin with
    // /dev/null, so stderr is the transport that survives container setup.
    // BLoader reopens its own fd 2 read-only through procfs and scans the
    // pre-filled frame before any other runner stderr output in the buffer.
    let (reader, writer) =
        std::io::pipe().map_err(|error| format!("创建匿名凭证管道失败：{error}"))?;
    let reader: OwnedFd = reader.into();
    let capacity = rustix::pipe::fcntl_getpipe_size(&reader).unwrap_or(intro.len());
    if capacity > 0 && intro.len() > capacity {
        return Err(format!(
            "凭证引导帧 {} 字节超过管道容量 {capacity}",
            intro.len()
        ));
    }
    // The child must inherit the WRITE end as its stderr so runner/game
    // stderr reaches the pipe; the launcher keeps the READ end and pre-fills
    // the intro frame through the write end before spawn.
    let child_stderr = writer
        .try_clone()
        .map(std::process::Stdio::from)
        .map_err(|error| format!("复制匿名凭证管道失败：{error}"))?;
    {
        let mut frame_writer = writer;
        frame_writer
            .write_all(&intro)
            .map_err(|error| format!("写入凭证引导帧失败：{error}"))?;
    }
    let listener = SocketListener { fd: socket_fd, key };
    Ok((listener, reader, child_stderr))
}

/// Intro frame: magic + name length + abstract name + one-time key. The frame
/// is ~70 bytes, far below any kernel pipe capacity.
fn encode_intro_frame(socket_name: &[u8], key: &[u8; INTRO_KEY_SIZE]) -> Result<Vec<u8>, String> {
    if socket_name.is_empty() || socket_name.len() > 0xFFFF {
        return Err("凭证套接字名称长度无效".to_string());
    }
    let mut frame = Vec::with_capacity(INTRO_HEADER_SIZE + socket_name.len() + key.len());
    frame.extend_from_slice(INTRO_MAGIC);
    frame.extend_from_slice(&(socket_name.len() as u16).to_le_bytes());
    frame.extend_from_slice(socket_name);
    frame.extend_from_slice(key);
    Ok(frame)
}

#[expect(
    unsafe_code,
    reason = "PR_SET_DUMPABLE keeps the credential pipe read end private to the launcher process"
)]
fn protect_process_fds() {
    unsafe extern "C" {
        fn prctl(option: i32, ...) -> i32;
    }
    // Best effort: other local processes with the same UID must not be able
    // to open this process's /proc/<pid>/fd entries and intercept credentials.
    // SAFETY: PR_SET_DUMPABLE takes numeric arguments and borrows no pointers.
    unsafe {
        let _ = prctl(4, 0, 0, 0, 0);
    }
}

pub(super) fn prepare(
    profile_id: &str,
    gamertag: &str,
    device_json: &[u8],
) -> Result<PreparedLaunchAuth, String> {
    if device_json.is_empty() {
        return Err("Xbox 预认证数据为空".to_string());
    }
    if device_json.len() > MAX_PAYLOAD_SIZE {
        return Err("Xbox 预认证数据超过安全传输上限".to_string());
    }
    if !session_is_current(device_json, profile_id) {
        return Err("Xbox 会话账号不匹配或令牌即将过期，请重试启动".to_string());
    }
    Ok(PreparedLaunchAuth {
        xuid: profile_id.to_owned(),
        payload: Mutex::new(Some(Zeroizing::new(device_json.to_vec()))),
        listener: Mutex::new(None),
        read_guard: Mutex::new(None),
        gamertag: gamertag.to_string(),
    })
}

fn encode_socket_frame(payload: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    if payload.is_empty() || payload.len() > MAX_PAYLOAD_SIZE {
        return Err("Xbox 会话载荷长度无效".to_string());
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("生成安全管道时间戳失败：{error}"))?
        .as_secs();
    let digest: [u8; 32] = Sha256::digest(payload).into();
    let mut frame = Zeroizing::new(Vec::with_capacity(FRAME_HEADER_SIZE + payload.len()));
    frame.extend_from_slice(FRAME_MAGIC);
    frame.extend_from_slice(&FRAME_VERSION.to_le_bytes());
    frame.extend_from_slice(&CHANNEL_ABSTRACT_SOCKET.to_le_bytes());
    frame.extend_from_slice(&now.to_le_bytes());
    frame.extend_from_slice(&now.saturating_add(MIN_VALIDITY_SECONDS).to_le_bytes());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&0u32.to_le_bytes());
    frame.extend_from_slice(&digest);
    frame.extend_from_slice(&[0u8; 8]);
    frame.extend_from_slice(payload);
    Ok(frame)
}

pub(super) fn session_is_current(json: &[u8], xuid: &str) -> bool {
    #[derive(Deserialize)]
    struct Session<'a> {
        xbl_xuid: &'a str,
        xbl_token_expiry_epoch: &'a str,
        sisu_expiry_epoch: &'a str,
        mp_expiry_epoch: &'a str,
        realms_expiry_epoch: &'a str,
        #[serde(borrow)]
        lic_expiry_epoch: Option<&'a str>,
        #[serde(borrow)]
        achievements_expiry_epoch: Option<&'a str>,
    }
    let Ok(session) = serde_json::from_slice::<Session>(json) else {
        return false;
    };
    let deadline = chrono::Utc::now().timestamp().saturating_add(120);
    session.xbl_xuid == xuid
        && [
            session.xbl_token_expiry_epoch,
            session.sisu_expiry_epoch,
            session.mp_expiry_epoch,
            session.realms_expiry_epoch,
        ]
        .into_iter()
        .chain(session.lic_expiry_epoch)
        .chain(session.achievements_expiry_epoch)
        .all(|expiry| expiry.parse::<i64>().is_ok_and(|time| time > deadline))
}

// ---------------------------------------------------------------------------
// Legacy plaintext cleanup (never writes credentials)
// ---------------------------------------------------------------------------

/// Removes plaintext refresh tokens left by older launcher versions. New
/// launches never write to the Wine registry.
pub(super) fn clear_all_prefix_credentials() -> Result<(), String> {
    let prefixes_directory = file_ops::prefixes_dir();
    let entries = match std::fs::read_dir(&prefixes_directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "读取兼容环境目录 {} 失败：{error}",
                prefixes_directory.display()
            ));
        }
    };
    let mut failures = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => {
                let registry_path = wine_system_registry_path(&entry.path());
                if registry_path.is_file()
                    && let Err(error) = remove_refresh_token_from_registry(&registry_path)
                {
                    failures.push(error);
                }
            }
            Err(error) => failures.push(format!("读取兼容环境条目失败：{error}")),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("；"))
    }
}

/// Removes stale temporary credential files created by older versions.
pub(super) fn clear_stale_temporary_credentials() -> Result<(), String> {
    let shared_memory = Path::new("/dev/shm");
    if !shared_memory.is_dir() {
        return Ok(());
    }
    let entries = std::fs::read_dir(shared_memory)
        .map_err(|error| format!("读取临时凭证目录失败：{error}"))?;
    let mut failures = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                failures.push(format!("读取临时凭证条目失败：{error}"));
                continue;
            }
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with("bmcbl-auth-") {
            continue;
        }
        match entry.file_type() {
            Ok(file_type) if file_type.is_dir() && !file_type.is_symlink() => {
                if let Err(error) = std::fs::remove_dir_all(entry.path()) {
                    failures.push(format!("清除旧的登录临时凭证失败：{error}"));
                }
            }
            Ok(_) => {}
            Err(error) => failures.push(format!("检查登录临时凭证失败：{error}")),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("；"))
    }
}

fn remove_refresh_token_from_registry(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Ok(());
    }
    let contents = std::fs::read_to_string(path)
        .map_err(|error| format!("读取旧版 WineGDK 注册表失败：{error}"))?;
    if !contents.starts_with("WINE REGISTRY Version") {
        return Err("拒绝修改格式无效的 Wine 系统注册表".to_string());
    }
    let updated = update_registry_section(&contents, None);
    if updated == contents {
        return Ok(());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "WineGDK 注册表路径没有父目录".to_string())?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("创建 WineGDK 注册表临时文件失败：{error}"))?;
    temporary
        .write_all(updated.as_bytes())
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(|error| format!("写入 WineGDK 注册表临时文件失败：{error}"))?;
    if let Ok(metadata) = std::fs::metadata(path) {
        temporary
            .as_file()
            .set_permissions(metadata.permissions())
            .map_err(|error| format!("保留 WineGDK 注册表权限失败：{error}"))?;
    }
    temporary
        .persist(path)
        .map_err(|error| format!("原子保存 WineGDK 注册表失败：{}", error.error))?;
    std::fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| format!("同步 WineGDK 注册表目录失败：{error}"))?;
    Ok(())
}

fn wine_system_registry_path(prefix_path: &Path) -> std::path::PathBuf {
    let direct_registry = prefix_path.join("system.reg");
    if direct_registry.is_file() {
        direct_registry
    } else {
        prefix_path.join("pfx/system.reg")
    }
}

fn update_registry_section(contents: &str, value: Option<&str>) -> String {
    let mut output = Vec::new();
    let mut in_section = false;
    let mut section_found = false;
    let mut value_written = false;

    for line in contents.lines() {
        let is_section = line.starts_with('[');
        if is_section && in_section && !value_written {
            if let Some(value) = value {
                output.push(format!("{REFRESH_TOKEN_VALUE}{value}"));
                value_written = true;
            }
        }
        if is_section {
            in_section = line.starts_with(WINE_GDK_SECTION);
            section_found |= in_section;
        }
        if in_section && line.starts_with(REFRESH_TOKEN_VALUE) {
            if let Some(value) = value
                && !value_written
            {
                output.push(format!("{REFRESH_TOKEN_VALUE}{value}"));
                value_written = true;
            }
            continue;
        }
        output.push(line.to_string());
    }

    if in_section && !value_written {
        if let Some(value) = value {
            output.push(format!("{REFRESH_TOKEN_VALUE}{value}"));
        }
    } else if !section_found {
        if let Some(value) = value {
            if !output.last().is_none_or(String::is_empty) {
                output.push(String::new());
            }
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_secs());
            output.push(format!("{WINE_GDK_SECTION} {timestamp}"));
            output.push(format!("{REFRESH_TOKEN_VALUE}{value}"));
        }
    }

    if contents.ends_with('\n') || output.is_empty() {
        format!("{}\n", output.join("\n"))
    } else {
        output.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FRAME_HEADER_SIZE, FRAME_MAGIC, FRAME_VERSION, INTRO_HEADER_SIZE, INTRO_KEY_SIZE,
        INTRO_MAGIC, create_stderr_channel, encode_socket_frame, session_is_current,
    };

    #[test]
    fn socket_frame_header_is_well_formed() {
        let frame = encode_socket_frame(b"{\"session\":true}").expect("frame should encode");
        assert_eq!(&frame[..8], FRAME_MAGIC);
        assert_eq!(
            u32::from_le_bytes(frame[8..12].try_into().unwrap()),
            FRAME_VERSION
        );
        assert_eq!(u32::from_le_bytes(frame[12..16].try_into().unwrap()), 2);
        assert_eq!(
            u32::from_le_bytes(frame[32..36].try_into().unwrap()) as usize,
            b"{\"session\":true}".len()
        );
        assert_eq!(frame.len(), FRAME_HEADER_SIZE + b"{\"session\":true}".len());
    }

    #[test]
    fn socket_channel_prefills_intro_frame_on_stderr_pipe() {
        use std::io::Read as _;
        let payload = br#"{"xbl_xuid":"42"}"#;
        let (_listener, reader, _child_stderr) =
            create_stderr_channel(payload).expect("channel should be created");
        let mut reader = std::fs::File::from(reader);
        let mut header = [0u8; INTRO_HEADER_SIZE];
        reader
            .read_exact(&mut header)
            .expect("intro header should be pre-filled");
        assert_eq!(&header[..8], INTRO_MAGIC);
        let name_len = u16::from_le_bytes([header[8], header[9]]) as usize;
        assert!(name_len > 0 && name_len <= 108);
        let mut body = vec![0u8; name_len + INTRO_KEY_SIZE];
        reader
            .read_exact(&mut body)
            .expect("intro name and key should be pre-filled");
        assert!(
            body[0].is_ascii_alphabetic(),
            "abstract socket name must not carry a leading NUL on the wire"
        );
    }

    #[test]
    fn launcher_fields_join_the_session_document_before_it_is_served() {
        let data = serde_json::json!({
            "xbl_xuid": "123",
            "xbl_token": "token-A",
            "xbl_token_expiry_epoch": "4102444800",
            "sisu_expiry_epoch": "4102444800",
            "mp_expiry_epoch": "4102444800",
            "realms_expiry_epoch": "4102444800"
        });
        let prepared = super::prepare("123", "gamertag", &serde_json::to_vec(&data).unwrap())
            .expect("session should be prepared");
        prepared
            .extend_payload([("cloud_saves_record_b64".to_owned(), "AAAA".into())])
            .expect("launcher fields should join the document");
        {
            let payload = prepared.payload.lock().unwrap();
            let served: serde_json::Value =
                serde_json::from_slice(payload.as_ref().unwrap()).unwrap();
            assert_eq!(served["xbl_token"], "token-A");
            assert_eq!(served["cloud_saves_record_b64"], "AAAA");
            assert!(session_is_current(payload.as_ref().unwrap(), "123"));
        }
        let oversized = "A".repeat(super::MAX_PAYLOAD_SIZE);
        assert!(
            prepared
                .extend_payload([("cloud_saves_record_b64".to_owned(), oversized.into())])
                .is_err()
        );
        // Once served, the one-shot document cannot be extended anymore.
        assert!(prepared.payload.lock().unwrap().take().is_some());
        assert!(
            prepared
                .extend_payload([("cloud_saves_record_b64".to_owned(), "AAAA".into())])
                .is_err()
        );
    }

    #[test]
    fn session_validation_requires_matching_identity_and_fresh_tokens() {
        let mut data = serde_json::json!({
            "xbl_xuid": "123",
            "xbl_token_expiry_epoch": "4102444800",
            "sisu_expiry_epoch": "4102444800",
            "mp_expiry_epoch": "4102444800",
            "realms_expiry_epoch": "4102444800"
        });
        let valid = |value: &serde_json::Value, id| {
            session_is_current(&serde_json::to_vec(value).unwrap(), id)
        };
        assert!(valid(&data, "123"));
        assert!(!valid(&data, "456"));
        data["lic_expiry_epoch"] = "0".into();
        assert!(!valid(&data, "123"));
        data["lic_expiry_epoch"] = "4102444800".into();
        data["achievements_expiry_epoch"] = "0".into();
        assert!(!valid(&data, "123"));
    }
}
