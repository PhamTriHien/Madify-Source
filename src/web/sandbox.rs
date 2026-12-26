//! Windows site-isolation sandbox primitives: Job Objects, Restricted Tokens,
//! AppContainer SID derivation, framed Named Pipe IPC, per-site instance
//! orchestration, and MV3 extension service-worker idle hibernation tracking.

use super::url::ParsedUrl;
use std::collections::{BTreeSet, HashMap};
use std::ffi::c_void;
use std::fmt;
use std::mem::size_of;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::core::{Error as WinError, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE,
};
use windows::Win32::Security::Isolation::DeriveAppContainerSidFromAppContainerName;
use windows::Win32::Security::{
    CreateRestrictedToken, CreateWellKnownSid, FreeSid, GetSidIdentifierAuthority,
    GetSidSubAuthority, GetSidSubAuthorityCount, IsTokenRestricted, IsValidSid,
    WinRestrictedCodeSid, DISABLE_MAX_PRIVILEGE, LUA_TOKEN, PSID, SECURITY_MAX_SID_SIZE, SID,
    SID_AND_ATTRIBUTES, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
    JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    JOB_OBJECT_UILIMIT_DESKTOP, JOB_OBJECT_UILIMIT_EXITWINDOWS, JOB_OBJECT_UILIMIT_GLOBALATOMS,
    JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
};
use windows::Win32::System::Pipes::{
    CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcessToken,
};

// Synchronous OVERLAPPED-free bindings keep Win32_System_IO out of Cargo.toml.
#[link(name = "kernel32")]
extern "system" {
    fn ConnectNamedPipe(hnamedpipe: HANDLE, lpoverlapped: *mut c_void) -> i32;
    fn ReadFile(
        hfile: HANDLE,
        lpbuffer: *mut u8,
        nnumberofbytestoread: u32,
        lpnumberofbytesread: *mut u32,
        lpoverlapped: *mut c_void,
    ) -> i32;
    fn WriteFile(
        hfile: HANDLE,
        lpbuffer: *const u8,
        nnumberofbytestowrite: u32,
        lpnumberofbyteswritten: *mut u32,
        lpoverlapped: *mut c_void,
    ) -> i32;
}

#[allow(dead_code)]
pub const DEFAULT_SITE_MEMORY_LIMIT_BYTES: usize = 512 * 1024 * 1024;
#[allow(dead_code)]
pub const DEFAULT_SITE_MAX_PROCESSES: u32 = 2;
#[allow(dead_code)]
pub const MAX_IPC_FRAME_BYTES: usize = 16 * 1024 * 1024;
#[allow(dead_code)]
pub const IPC_PIPE_BUFFER_BYTES: u32 = 64 * 1024;
#[allow(dead_code)]
pub const SW_DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

const IPC_HEADER_BYTES: usize = 6;
const IPC_COALESCE_LIMIT: usize = 64 * 1024;

static PIPE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

struct SidGuard(PSID);

impl Drop for SidGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { FreeSid(self.0) };
        }
    }
}

fn encode_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn format_sid(psid: PSID) -> Result<String, String> {
    if psid.is_invalid() {
        return Err("SID pointer is null".to_string());
    }
    if !unsafe { IsValidSid(psid) }.as_bool() {
        return Err("Win32 IsValidSid rejected derived SID".to_string());
    }

    let revision = unsafe { (*(psid.0 as *const SID)).Revision };
    let auth_ptr = unsafe { GetSidIdentifierAuthority(psid) };
    if auth_ptr.is_null() {
        return Err("GetSidIdentifierAuthority returned null".to_string());
    }
    let auth_bytes = unsafe { (*auth_ptr).Value };

    let sub_count_ptr = unsafe { GetSidSubAuthorityCount(psid) };
    if sub_count_ptr.is_null() {
        return Err("GetSidSubAuthorityCount returned null".to_string());
    }
    let sub_count = u32::from(unsafe { *sub_count_ptr });

    let mut out = String::with_capacity(48);
    if auth_bytes[0] == 0 && auth_bytes[1] == 0 {
        let auth_u32 =
            u32::from_be_bytes([auth_bytes[2], auth_bytes[3], auth_bytes[4], auth_bytes[5]]);
        let _ = fmt::write(&mut out, format_args!("S-{revision}-{auth_u32}"));
    } else {
        let auth_u64 = u64::from_be_bytes([
            0,
            0,
            auth_bytes[0],
            auth_bytes[1],
            auth_bytes[2],
            auth_bytes[3],
            auth_bytes[4],
            auth_bytes[5],
        ]);
        let _ = fmt::write(&mut out, format_args!("S-{revision}-0x{auth_u64:x}"));
    }

    for idx in 0..sub_count {
        let sub_ptr = unsafe { GetSidSubAuthority(psid, idx) };
        if sub_ptr.is_null() {
            return Err(format!("GetSidSubAuthority({idx}) returned null"));
        }
        let sub = unsafe { *sub_ptr };
        let _ = fmt::write(&mut out, format_args!("-{sub}"));
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// 1. Windows Job Object Resource Sandbox
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobLimits {
    pub max_memory_bytes: usize,
    pub max_processes: u32,
    pub restrict_ui: bool,
}

impl Default for JobLimits {
    fn default() -> Self {
        Self {
            max_memory_bytes: DEFAULT_SITE_MEMORY_LIMIT_BYTES,
            max_processes: DEFAULT_SITE_MAX_PROCESSES,
            restrict_ui: true,
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JobAccounting {
    pub active_processes: u32,
    pub total_processes: u32,
    pub peak_process_memory_used: usize,
}

#[allow(dead_code)]
#[derive(Debug)]
pub struct SandboxJob {
    handle: HANDLE,
    limits: JobLimits,
}

// Kernel Job Object handles are safe to share and close across threads.
unsafe impl Send for SandboxJob {}
unsafe impl Sync for SandboxJob {}

#[allow(dead_code)]
impl SandboxJob {
    pub fn new(limits: JobLimits) -> Result<Self, String> {
        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|e| format!("CreateJobObjectW failed: {e}"))?;
        let job = Self { handle, limits };

        let mut limit_flags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        let mut ext = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        if limits.max_memory_bytes > 0 {
            limit_flags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            ext.ProcessMemoryLimit = limits.max_memory_bytes;
        }
        if limits.max_processes > 0 {
            limit_flags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
            ext.BasicLimitInformation.ActiveProcessLimit = limits.max_processes;
        }
        ext.BasicLimitInformation.LimitFlags = limit_flags;

        unsafe {
            SetInformationJobObject(
                job.handle,
                JobObjectExtendedLimitInformation,
                (&ext as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .map_err(|e| format!("SetInformationJobObject(ExtendedLimitInformation) failed: {e}"))?;

        if limits.restrict_ui {
            let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
                UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                    | JOB_OBJECT_UILIMIT_EXITWINDOWS
                    | JOB_OBJECT_UILIMIT_GLOBALATOMS
                    | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                    | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
            };
            unsafe {
                SetInformationJobObject(
                    job.handle,
                    JobObjectBasicUIRestrictions,
                    (&ui as *const JOBOBJECT_BASIC_UI_RESTRICTIONS).cast(),
                    size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
                )
            }
            .map_err(|e| format!("SetInformationJobObject(BasicUIRestrictions) failed: {e}"))?;
        }

        Ok(job)
    }

    pub fn handle(&self) -> HANDLE {
        self.handle
    }

    pub fn limits(&self) -> JobLimits {
        self.limits
    }

    pub fn assign_process(&self, proc_handle: HANDLE) -> Result<(), String> {
        if proc_handle.is_invalid() {
            return Err("assign_process received invalid process handle".to_string());
        }
        unsafe { AssignProcessToJobObject(self.handle, proc_handle) }
            .map_err(|e| format!("AssignProcessToJobObject failed: {e}"))
    }

    pub fn query_accounting(&self) -> Result<JobAccounting, String> {
        let mut basic = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        unsafe {
            QueryInformationJobObject(
                Some(self.handle),
                JobObjectBasicAccountingInformation,
                (&mut basic as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                None,
            )
        }
        .map_err(|e| format!("QueryInformationJobObject(BasicAccounting) failed: {e}"))?;

        let mut ext = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        unsafe {
            QueryInformationJobObject(
                Some(self.handle),
                JobObjectExtendedLimitInformation,
                (&mut ext as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                None,
            )
        }
        .map_err(|e| format!("QueryInformationJobObject(ExtendedLimit) failed: {e}"))?;

        Ok(JobAccounting {
            active_processes: basic.ActiveProcesses,
            total_processes: basic.TotalProcesses,
            peak_process_memory_used: ext.PeakProcessMemoryUsed,
        })
    }

    pub fn terminate(&self, exit_code: u32) -> Result<(), String> {
        unsafe { TerminateJobObject(self.handle, exit_code) }
            .map_err(|e| format!("TerminateJobObject failed: {e}"))
    }
}

impl Drop for SandboxJob {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            let _ = unsafe { CloseHandle(self.handle) };
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Restricted Token & AppContainer SID Isolation
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Debug)]
pub struct RestrictedToken {
    handle: HANDLE,
}

// Kernel access token handles are thread-safe to query and close across threads.
unsafe impl Send for RestrictedToken {}
unsafe impl Sync for RestrictedToken {}

#[allow(dead_code)]
impl RestrictedToken {
    pub fn create_for_current_process() -> Result<Self, String> {
        let mut base_token = HANDLE::default();
        let access = TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY;
        unsafe { OpenProcessToken(GetCurrentProcess(), access, &mut base_token) }
            .map_err(|e| format!("OpenProcessToken failed: {e}"))?;
        let _base_guard = HandleGuard(base_token);

        let mut sid_buf = [0u64; (SECURITY_MAX_SID_SIZE as usize).div_ceil(8)];
        let mut sid_len = SECURITY_MAX_SID_SIZE;
        let restricted_sid = PSID(sid_buf.as_mut_ptr().cast());
        unsafe {
            CreateWellKnownSid(
                WinRestrictedCodeSid,
                None,
                Some(restricted_sid),
                &mut sid_len,
            )
        }
        .map_err(|e| format!("CreateWellKnownSid(WinRestrictedCodeSid) failed: {e}"))?;
        let restricting_sids = [SID_AND_ATTRIBUTES {
            Sid: restricted_sid,
            Attributes: 0,
        }];

        let mut restricted = HANDLE::default();
        unsafe {
            CreateRestrictedToken(
                base_token,
                DISABLE_MAX_PRIVILEGE | LUA_TOKEN,
                None,
                None,
                Some(&restricting_sids),
                &mut restricted,
            )
        }
        .map_err(|e| format!("CreateRestrictedToken failed: {e}"))?;

        if restricted.is_invalid() {
            return Err("CreateRestrictedToken returned invalid handle".to_string());
        }

        Ok(Self { handle: restricted })
    }

    pub fn handle(&self) -> HANDLE {
        self.handle
    }

    pub fn is_restricted(&self) -> bool {
        unsafe { IsTokenRestricted(self.handle) }.is_ok()
    }
}

impl Drop for RestrictedToken {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            let _ = unsafe { CloseHandle(self.handle) };
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppContainerIdentity {
    pub moniker: String,
    pub sid: String,
}

#[allow(dead_code)]
impl AppContainerIdentity {
    pub fn derive_for_site(site_key: &SiteInstanceKey) -> Result<Self, String> {
        let seed = site_key.moniker_seed();
        let digest = fnv1a_64(seed.as_bytes());
        let moniker = format!("Madify.Site.{digest:016x}");
        let wide = encode_wide_null(&moniker);

        let psid = unsafe { DeriveAppContainerSidFromAppContainerName(PCWSTR(wide.as_ptr())) }
            .map_err(|e| format!("DeriveAppContainerSidFromAppContainerName failed: {e}"))?;
        let _sid_guard = SidGuard(psid);

        let sid = format_sid(psid)?;
        Ok(Self { moniker, sid })
    }
}

// ---------------------------------------------------------------------------
// 3. Framed Named Pipe IPC
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[repr(u16)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IpcOpcode {
    HeartbeatPing = 1,
    HeartbeatPong = 2,
    Navigate = 3,
    EvalJs = 4,
    DisplayListCommit = 5,
    InputForward = 6,
    CrashReport = 7,
    Shutdown = 8,
}

#[allow(dead_code)]
impl IpcOpcode {
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            1 => Some(Self::HeartbeatPing),
            2 => Some(Self::HeartbeatPong),
            3 => Some(Self::Navigate),
            4 => Some(Self::EvalJs),
            5 => Some(Self::DisplayListCommit),
            6 => Some(Self::InputForward),
            7 => Some(Self::CrashReport),
            8 => Some(Self::Shutdown),
            _ => None,
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IpcFrame {
    pub opcode: IpcOpcode,
    pub payload: Vec<u8>,
}

#[allow(dead_code)]
impl IpcFrame {
    pub fn new(opcode: IpcOpcode, payload: Vec<u8>) -> Self {
        Self { opcode, payload }
    }

    pub fn empty(opcode: IpcOpcode) -> Self {
        Self {
            opcode,
            payload: Vec::new(),
        }
    }
}

#[allow(dead_code)]
pub fn next_ipc_pipe_name() -> String {
    let pid = unsafe { GetCurrentProcessId() };
    let seq = PIPE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!(r"\\.\pipe\madify-site-{pid}-{seq}")
}

fn write_exact(handle: HANDLE, mut buf: &[u8]) -> Result<(), String> {
    while !buf.is_empty() {
        let chunk_len = buf.len().min(u32::MAX as usize) as u32;
        let mut written: u32 = 0;
        let ok = unsafe {
            WriteFile(
                handle,
                buf.as_ptr(),
                chunk_len,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(format!("WriteFile failed: {}", WinError::from_thread()));
        }
        if written == 0 {
            return Err("WriteFile wrote 0 bytes (pipe closed)".to_string());
        }
        buf = &buf[written as usize..];
    }
    Ok(())
}

fn read_exact(handle: HANDLE, mut buf: &mut [u8]) -> Result<(), String> {
    while !buf.is_empty() {
        let chunk_len = buf.len().min(u32::MAX as usize) as u32;
        let mut read_bytes: u32 = 0;
        let ok = unsafe {
            ReadFile(
                handle,
                buf.as_mut_ptr(),
                chunk_len,
                &mut read_bytes,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(format!("ReadFile failed: {}", WinError::from_thread()));
        }
        if read_bytes == 0 {
            return Err("ReadFile reached EOF (pipe closed by peer)".to_string());
        }
        buf = &mut buf[read_bytes as usize..];
    }
    Ok(())
}

fn send_frame_on(handle: HANDLE, frame: &IpcFrame) -> Result<(), String> {
    if frame.payload.len() > MAX_IPC_FRAME_BYTES {
        return Err(format!(
            "IPC frame payload {} exceeds maximum {} bytes",
            frame.payload.len(),
            MAX_IPC_FRAME_BYTES
        ));
    }
    let len_bytes = (frame.payload.len() as u32).to_le_bytes();
    let op_bytes = frame.opcode.as_u16().to_le_bytes();
    let header = [
        len_bytes[0],
        len_bytes[1],
        len_bytes[2],
        len_bytes[3],
        op_bytes[0],
        op_bytes[1],
    ];

    if frame.payload.len() <= IPC_COALESCE_LIMIT {
        let mut packet = Vec::with_capacity(IPC_HEADER_BYTES + frame.payload.len());
        packet.extend_from_slice(&header);
        packet.extend_from_slice(&frame.payload);
        write_exact(handle, &packet)
    } else {
        write_exact(handle, &header)?;
        write_exact(handle, &frame.payload)
    }
}

fn recv_frame_on(handle: HANDLE) -> Result<IpcFrame, String> {
    let mut header = [0u8; IPC_HEADER_BYTES];
    read_exact(handle, &mut header)?;

    let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let raw_opcode = u16::from_le_bytes([header[4], header[5]]);
    let opcode = IpcOpcode::from_u16(raw_opcode)
        .ok_or_else(|| format!("unknown IPC opcode: {raw_opcode}"))?;

    if len > MAX_IPC_FRAME_BYTES {
        return Err(format!(
            "incoming IPC frame payload {len} exceeds maximum {MAX_IPC_FRAME_BYTES} bytes"
        ));
    }

    let mut payload = vec![0u8; len];
    if len > 0 {
        read_exact(handle, &mut payload)?;
    }

    Ok(IpcFrame { opcode, payload })
}

#[allow(dead_code)]
#[derive(Debug)]
pub struct IpcPipeServer {
    handle: HANDLE,
    pipe_name: String,
}

unsafe impl Send for IpcPipeServer {}

#[allow(dead_code)]
impl IpcPipeServer {
    pub fn create(pipe_name: &str) -> Result<Self, String> {
        if pipe_name.is_empty() {
            return Err("named pipe path cannot be empty".to_string());
        }
        let wide = encode_wide_null(pipe_name);
        let pipe_mode =
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                pipe_mode,
                1,
                IPC_PIPE_BUFFER_BYTES,
                IPC_PIPE_BUFFER_BYTES,
                0,
                None,
            )
        };
        if handle.is_invalid() {
            return Err(format!(
                "CreateNamedPipeW({pipe_name}) failed: {}",
                WinError::from_thread()
            ));
        }
        Ok(Self {
            handle,
            pipe_name: pipe_name.to_string(),
        })
    }

    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    pub fn accept(&self) -> Result<(), String> {
        let connected = unsafe { ConnectNamedPipe(self.handle, std::ptr::null_mut()) };
        if connected != 0 {
            return Ok(());
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_PIPE_CONNECTED {
            return Ok(());
        }
        Err(format!(
            "ConnectNamedPipe({}) failed: {}",
            self.pipe_name,
            WinError::from_thread()
        ))
    }

    pub fn send_frame(&self, frame: &IpcFrame) -> Result<(), String> {
        send_frame_on(self.handle, frame)
    }

    pub fn recv_frame(&self) -> Result<IpcFrame, String> {
        recv_frame_on(self.handle)
    }

    pub fn flush(&self) -> Result<(), String> {
        unsafe { FlushFileBuffers(self.handle) }
            .map_err(|e| format!("FlushFileBuffers({}) failed: {e}", self.pipe_name))
    }
}

impl Drop for IpcPipeServer {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            let _ = unsafe { DisconnectNamedPipe(self.handle) };
            let _ = unsafe { CloseHandle(self.handle) };
        }
    }
}

#[allow(dead_code)]
#[derive(Debug)]
pub struct IpcPipeClient {
    handle: HANDLE,
    pipe_name: String,
}

unsafe impl Send for IpcPipeClient {}

#[allow(dead_code)]
impl IpcPipeClient {
    pub fn connect(pipe_name: &str) -> Result<Self, String> {
        if pipe_name.is_empty() {
            return Err("named pipe path cannot be empty".to_string());
        }
        let wide = encode_wide_null(pipe_name);
        let access = GENERIC_READ.0 | GENERIC_WRITE.0;
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                access,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|e| format!("CreateFileW({pipe_name}) failed: {e}"))?;

        Ok(Self {
            handle,
            pipe_name: pipe_name.to_string(),
        })
    }

    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    pub fn send_frame(&self, frame: &IpcFrame) -> Result<(), String> {
        send_frame_on(self.handle, frame)
    }

    pub fn recv_frame(&self) -> Result<IpcFrame, String> {
        recv_frame_on(self.handle)
    }

    pub fn flush(&self) -> Result<(), String> {
        unsafe { FlushFileBuffers(self.handle) }
            .map_err(|e| format!("FlushFileBuffers({}) failed: {e}", self.pipe_name))
    }
}

impl Drop for IpcPipeClient {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            let _ = unsafe { CloseHandle(self.handle) };
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Site Isolation Manager
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SiteInstanceKey {
    pub scheme: String,
    pub site: String,
}

#[allow(dead_code)]
impl SiteInstanceKey {
    pub fn from_url(url: &str) -> Self {
        let Some(parsed) = ParsedUrl::parse(url) else {
            return Self {
                scheme: "opaque".to_string(),
                site: "invalid".to_string(),
            };
        };

        match parsed.scheme.as_str() {
            "http" | "https" | "ws" | "wss" => {
                let host = parsed.host.trim_end_matches('.');
                let site = if host.is_empty() {
                    "opaque".to_string()
                } else {
                    registrable_site(host)
                };
                Self {
                    scheme: parsed.scheme,
                    site,
                }
            }
            "chrome-extension" | "moz-extension" | "extension" => {
                let id = parsed.host.trim_end_matches('.').to_string();
                Self {
                    scheme: parsed.scheme,
                    site: id,
                }
            }
            "madify" => {
                let target = if !parsed.host.is_empty() {
                    parsed.host
                } else {
                    parsed.path.trim_start_matches('/').to_string()
                };
                Self {
                    scheme: parsed.scheme,
                    site: target,
                }
            }
            "file" => {
                let target = if parsed.host.is_empty() {
                    "local".to_string()
                } else {
                    parsed.host
                };
                Self {
                    scheme: parsed.scheme,
                    site: target,
                }
            }
            "about" => Self {
                scheme: parsed.scheme,
                site: parsed.path.to_ascii_lowercase(),
            },
            _ => {
                let target = if !parsed.host.is_empty() {
                    parsed.host
                } else {
                    let head = parsed.path.split(',').next().unwrap_or("");
                    head.to_ascii_lowercase()
                };
                Self {
                    scheme: parsed.scheme,
                    site: target,
                }
            }
        }
    }

    pub fn moniker_seed(&self) -> String {
        format!("{}://{}", self.scheme, self.site)
    }
}

impl fmt::Display for SiteInstanceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}", self.scheme, self.site)
    }
}

fn is_multi_part_public_suffix(sld: &str, tld: &str) -> bool {
    matches!(
        (sld, tld),
        ("co" | "org" | "ac" | "gov" | "me" | "net" | "sch", "uk")
            | ("com" | "net" | "org" | "edu" | "gov" | "asn" | "id", "au")
            | ("co" | "ne" | "or" | "ac" | "go" | "ed" | "gr" | "lg", "jp")
            | ("com" | "net" | "org" | "gov" | "edu" | "ac", "cn")
            | ("com" | "net" | "org" | "edu" | "gov" | "int" | "ac" | "biz" | "info", "vn")
            | ("com" | "net" | "org" | "gov" | "edu" | "mil", "br")
            | ("com" | "net" | "org" | "edu" | "gov" | "per", "sg")
            | ("co" | "ne" | "or" | "re" | "pe" | "go" | "mil" | "ac", "kr")
            | ("co" | "net" | "org" | "govt" | "ac" | "school", "nz")
            | ("co" | "net" | "org" | "gov" | "ac" | "res" | "edu" | "nic", "in")
            | ("com" | "net" | "org" | "edu" | "gov" | "idv", "tw")
            | ("com" | "net" | "org" | "edu" | "gov" | "idv", "hk")
            | ("com" | "net" | "org" | "gob" | "edu", "mx")
            | ("co" | "org" | "net" | "gov" | "ac" | "edu", "za")
            | ("com" | "net" | "org" | "gov" | "edu" | "gen" | "biz", "tr")
            | ("com" | "net" | "org" | "gob" | "edu" | "gov", "ar")
            | ("com" | "net" | "org" | "gov" | "edu", "my")
            | ("co" | "or" | "ac" | "go" | "web" | "my" | "sch" | "biz", "id")
            | ("co" | "in" | "ac" | "go" | "or" | "mi", "th")
            | ("com" | "net" | "org" | "gov" | "edu" | "mil", "ph")
    )
}

fn registrable_site(host: &str) -> String {
    if host.starts_with('[') || host.parse::<Ipv4Addr>().is_ok() {
        return host.to_string();
    }
    let labels: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() <= 2 {
        return labels.join(".");
    }
    let n = labels.len();
    if is_multi_part_public_suffix(labels[n - 2], labels[n - 1]) {
        format!("{}.{}.{}", labels[n - 3], labels[n - 2], labels[n - 1])
    } else {
        format!("{}.{}", labels[n - 2], labels[n - 1])
    }
}

#[allow(dead_code)]
#[derive(Debug)]
pub struct SiteInstance {
    pub id: u64,
    pub key: SiteInstanceKey,
    pub job: SandboxJob,
    pub app_container: AppContainerIdentity,
    pub pipe_name: String,
    pub tabs: BTreeSet<isize>,
    pub crash_count: usize,
}

#[allow(dead_code)]
#[derive(Debug)]
pub struct SiteInstanceManager {
    limits: JobLimits,
    next_instance_id: u64,
    instances: HashMap<SiteInstanceKey, SiteInstance>,
    tab_to_site: HashMap<isize, SiteInstanceKey>,
}

impl Default for SiteInstanceManager {
    fn default() -> Self {
        Self::new(JobLimits::default())
    }
}

#[allow(dead_code)]
impl SiteInstanceManager {
    pub fn new(limits: JobLimits) -> Self {
        Self {
            limits,
            next_instance_id: 1,
            instances: HashMap::new(),
            tab_to_site: HashMap::new(),
        }
    }

    pub fn assign_tab(&mut self, hwnd_key: isize, url: &str) -> Result<SiteInstanceKey, String> {
        let new_key = SiteInstanceKey::from_url(url);
        if self.tab_to_site.get(&hwnd_key) == Some(&new_key) {
            return Ok(new_key);
        }

        if !self.instances.contains_key(&new_key) {
            let job = SandboxJob::new(self.limits)?;
            let app_container = AppContainerIdentity::derive_for_site(&new_key)?;
            let id = self.next_instance_id;
            self.next_instance_id += 1;
            let instance = SiteInstance {
                id,
                key: new_key.clone(),
                job,
                app_container,
                pipe_name: next_ipc_pipe_name(),
                tabs: BTreeSet::new(),
                crash_count: 0,
            };
            self.instances.insert(new_key.clone(), instance);
        }

        if let Some(old_key) = self.tab_to_site.insert(hwnd_key, new_key.clone()) {
            self.detach_tab_from_site(&old_key, hwnd_key);
        }

        if let Some(inst) = self.instances.get_mut(&new_key) {
            inst.tabs.insert(hwnd_key);
        }

        Ok(new_key)
    }

    pub fn remove_tab(&mut self, hwnd_key: isize) -> Option<SiteInstanceKey> {
        let old_key = self.tab_to_site.remove(&hwnd_key)?;
        self.detach_tab_from_site(&old_key, hwnd_key);
        Some(old_key)
    }

    pub fn site_for_tab(&self, hwnd_key: isize) -> Option<&SiteInstanceKey> {
        self.tab_to_site.get(&hwnd_key)
    }

    pub fn get_instance(&self, site_key: &SiteInstanceKey) -> Option<&SiteInstance> {
        self.instances.get(site_key)
    }

    pub fn instance_count(&self) -> usize {
        self.instances.len()
    }

    pub fn tab_count(&self) -> usize {
        self.tab_to_site.len()
    }

    pub fn record_site_crash(&mut self, site_key: &SiteInstanceKey) -> usize {
        let Some(inst) = self.instances.get_mut(site_key) else {
            return 0;
        };
        let _ = inst.job.terminate(1);
        if let Ok(fresh_job) = SandboxJob::new(self.limits) {
            inst.job = fresh_job;
            inst.pipe_name = next_ipc_pipe_name();
        }
        inst.crash_count = inst.crash_count.saturating_add(1);
        inst.crash_count
    }

    fn detach_tab_from_site(&mut self, site_key: &SiteInstanceKey, hwnd_key: isize) {
        let remove_site = match self.instances.get_mut(site_key) {
            Some(inst) => {
                inst.tabs.remove(&hwnd_key);
                inst.tabs.is_empty()
            }
            None => false,
        };
        if remove_site {
            self.instances.remove(site_key);
        }
    }
}

// ---------------------------------------------------------------------------
// 5. MV3 Extension Service Worker Idle Hibernation
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwState {
    pub last_activity: Instant,
    pub active_ports: usize,
    pub in_flight_ops: usize,
    pub hibernated: bool,
    pub hibernate_count: u64,
    pub wake_count: u64,
}

#[allow(dead_code)]
#[derive(Debug)]
pub struct SwHibernationTracker {
    timeout: Duration,
    workers: HashMap<String, SwState>,
}

impl Default for SwHibernationTracker {
    fn default() -> Self {
        Self::new(SW_DEFAULT_IDLE_TIMEOUT)
    }
}

#[allow(dead_code)]
impl SwHibernationTracker {
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            workers: HashMap::new(),
        }
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn register(&mut self, ext_id: &str, now: Instant) {
        self.workers.insert(
            ext_id.to_string(),
            SwState {
                last_activity: now,
                active_ports: 0,
                in_flight_ops: 0,
                hibernated: false,
                hibernate_count: 0,
                wake_count: 0,
            },
        );
    }

    pub fn touch(&mut self, ext_id: &str, now: Instant) -> bool {
        if let Some(state) = self.workers.get_mut(ext_id) {
            state.last_activity = now;
            if state.hibernated {
                state.hibernated = false;
                state.wake_count = state.wake_count.saturating_add(1);
                return true;
            }
            return false;
        }
        self.register(ext_id, now);
        false
    }

    pub fn inc_ports(&mut self, ext_id: &str) {
        if let Some(state) = self.workers.get_mut(ext_id) {
            state.active_ports = state.active_ports.saturating_add(1);
        }
    }

    pub fn dec_ports(&mut self, ext_id: &str) {
        if let Some(state) = self.workers.get_mut(ext_id) {
            state.active_ports = state.active_ports.saturating_sub(1);
        }
    }

    pub fn inc_in_flight(&mut self, ext_id: &str) {
        if let Some(state) = self.workers.get_mut(ext_id) {
            state.in_flight_ops = state.in_flight_ops.saturating_add(1);
        }
    }

    pub fn dec_in_flight(&mut self, ext_id: &str) {
        if let Some(state) = self.workers.get_mut(ext_id) {
            state.in_flight_ops = state.in_flight_ops.saturating_sub(1);
        }
    }

    pub fn collect_idle_to_hibernate(&mut self, now: Instant) -> Vec<String> {
        let mut to_hibernate = Vec::new();
        for (ext_id, state) in &mut self.workers {
            if state.hibernated || state.active_ports > 0 || state.in_flight_ops > 0 {
                continue;
            }
            if now.saturating_duration_since(state.last_activity) >= self.timeout {
                state.hibernated = true;
                state.hibernate_count = state.hibernate_count.saturating_add(1);
                to_hibernate.push(ext_id.clone());
            }
        }
        to_hibernate.sort();
        to_hibernate
    }

    pub fn is_hibernated(&self, ext_id: &str) -> bool {
        self.workers.get(ext_id).is_some_and(|s| s.hibernated)
    }

    pub fn stats(&self, ext_id: &str) -> Option<(bool, u64, u64)> {
        self.workers
            .get(ext_id)
            .map(|s| (s.hibernated, s.hibernate_count, s.wake_count))
    }

    pub fn state(&self, ext_id: &str) -> Option<&SwState> {
        self.workers.get(ext_id)
    }

    pub fn unregister(&mut self, ext_id: &str) -> bool {
        self.workers.remove(ext_id).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn phase5b_sandbox_job_restricted_token_named_pipe_ipc_and_site_isolation() {
        // 1. Real Windows Job Object creation and kernel accounting query.
        let job = SandboxJob::new(JobLimits::default()).expect("SandboxJob::new");
        let acct = job.query_accounting().expect("query_accounting");
        assert_eq!(acct.active_processes, 0);
        assert_eq!(acct.total_processes, 0);

        // 2. Real Windows Restricted Token from current process token.
        let token = RestrictedToken::create_for_current_process()
            .expect("RestrictedToken::create_for_current_process");
        assert!(
            token.is_restricted(),
            "expected CreateRestrictedToken output to report restricted"
        );

        // 3. Real deterministic AppContainer SID derivation.
        let github_key = SiteInstanceKey::from_url("https://github.com/madriztra/Madify");
        let api_github_key = SiteInstanceKey::from_url("https://api.github.com/repos");
        let example_key = SiteInstanceKey::from_url("https://example.com/index.html");
        let uk_sub_key = SiteInstanceKey::from_url("https://a.b.example.co.uk/docs");
        let uk_root_key = SiteInstanceKey::from_url("https://example.co.uk/");
        let file_key = SiteInstanceKey::from_url("file:///C:/Users/demo/index.html");
        let madify_key = SiteInstanceKey::from_url("madify://settings");
        assert_eq!(github_key, api_github_key);
        assert_ne!(github_key, example_key);
        assert_eq!(uk_sub_key, uk_root_key);
        assert_eq!(uk_root_key.site, "example.co.uk");
        assert_eq!(file_key.scheme, "file");
        assert_eq!(madify_key.scheme, "madify");
        assert_eq!(madify_key.site, "settings");
        assert_ne!(file_key, madify_key);

        let ac_github =
            AppContainerIdentity::derive_for_site(&github_key).expect("derive_for_site github");
        let ac_github_again = AppContainerIdentity::derive_for_site(&api_github_key)
            .expect("derive_for_site api.github");
        let ac_example =
            AppContainerIdentity::derive_for_site(&example_key).expect("derive_for_site example");
        assert!(
            ac_github.sid.starts_with("S-1-15-2-"),
            "unexpected AppContainer SID: {}",
            ac_github.sid
        );
        assert!(ac_github.moniker.len() <= 64);
        assert_eq!(ac_github, ac_github_again);
        assert_ne!(ac_github.sid, ac_example.sid);

        // 4. Real Framed Named Pipe IPC round-trip across threads.
        let pipe_name = next_ipc_pipe_name();
        let server = IpcPipeServer::create(&pipe_name).expect("IpcPipeServer::create");
        let oversized = IpcFrame::new(IpcOpcode::EvalJs, vec![0u8; MAX_IPC_FRAME_BYTES + 1]);
        assert!(server.send_frame(&oversized).is_err());
        let client_pipe = pipe_name.clone();
        let worker = thread::spawn(move || {
            let client = IpcPipeClient::connect(&client_pipe).expect("IpcPipeClient::connect");
            client
                .send_frame(&IpcFrame::new(IpcOpcode::HeartbeatPing, b"ping-5b3".to_vec()))
                .expect("client send ping");
            let pong = client.recv_frame().expect("client recv pong");
            assert_eq!(pong.opcode, IpcOpcode::HeartbeatPong);
            assert_eq!(pong.payload, b"pong-5b3");

            let nav = client.recv_frame().expect("client recv navigate");
            assert_eq!(nav.opcode, IpcOpcode::Navigate);
            assert_eq!(nav.payload, b"https://github.com/madriztra/Madify");
            client.flush().expect("client flush");
        });

        server.accept().expect("IpcPipeServer::accept");
        let ping = server.recv_frame().expect("server recv ping");
        assert_eq!(ping.opcode, IpcOpcode::HeartbeatPing);
        assert_eq!(ping.payload, b"ping-5b3");
        server
            .send_frame(&IpcFrame::new(IpcOpcode::HeartbeatPong, b"pong-5b3".to_vec()))
            .expect("server send pong");
        server
            .send_frame(&IpcFrame::new(
                IpcOpcode::Navigate,
                b"https://github.com/madriztra/Madify".to_vec(),
            ))
            .expect("server send navigate");
        server.flush().expect("server flush");
        worker.join().expect("ipc client thread join");

        // 5. SiteInstanceManager grouping, cross-site re-isolation, and crash isolation.
        let mut mgr = SiteInstanceManager::default();
        let k1 = mgr
            .assign_tab(101, "https://github.com/bar")
            .expect("assign tab 101");
        let k2 = mgr
            .assign_tab(102, "https://api.github.com/foo")
            .expect("assign tab 102");
        let k3 = mgr
            .assign_tab(103, "https://example.com/")
            .expect("assign tab 103");
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
        assert_eq!(mgr.instance_count(), 2);
        assert_eq!(mgr.tab_count(), 3);

        let gh_id = mgr.get_instance(&k1).expect("github site").id;
        let ex_id = mgr.get_instance(&k3).expect("example site").id;
        assert_ne!(gh_id, ex_id);

        assert_eq!(mgr.record_site_crash(&k1), 1);
        assert_eq!(mgr.get_instance(&k1).expect("github after crash").crash_count, 1);
        assert_eq!(mgr.get_instance(&k3).expect("example unaffected").crash_count, 0);
        assert_eq!(mgr.get_instance(&k3).expect("example id unchanged").id, ex_id);

        // Cross-site navigation moves tab 103 to a distinct extension site and drops empty example.com.
        let ext_key = mgr
            .assign_tab(103, "chrome-extension://abcdefghijklmnop/popup.html")
            .expect("re-isolate tab 103");
        assert_eq!(ext_key.scheme, "chrome-extension");
        assert_eq!(ext_key.site, "abcdefghijklmnop");
        assert!(mgr.get_instance(&k3).is_none());
        assert_eq!(mgr.instance_count(), 2);

        mgr.remove_tab(101);
        assert!(mgr.get_instance(&k1).is_some());
        mgr.remove_tab(102);
        assert!(mgr.get_instance(&k1).is_none());
        mgr.remove_tab(103);
        assert_eq!(mgr.instance_count(), 0);
        assert_eq!(mgr.tab_count(), 0);

        // 6. MV3 Service Worker idle hibernation & transparent wake.
        let t0 = Instant::now();
        let mut sw = SwHibernationTracker::new(Duration::from_secs(30));
        sw.register("ext-idle", t0);
        sw.register("ext-port", t0);
        sw.register("ext-inflight", t0);

        sw.inc_ports("ext-port");
        sw.inc_in_flight("ext-inflight");

        // Before timeout: nothing hibernates.
        assert!(sw
            .collect_idle_to_hibernate(t0 + Duration::from_secs(29))
            .is_empty());

        // At timeout: only ext-idle hibernates; active port and in-flight op keep others awake.
        let hibernated = sw.collect_idle_to_hibernate(t0 + Duration::from_secs(30));
        assert_eq!(hibernated, vec!["ext-idle".to_string()]);
        assert!(sw.is_hibernated("ext-idle"));
        assert!(!sw.is_hibernated("ext-port"));
        assert!(!sw.is_hibernated("ext-inflight"));
        assert_eq!(sw.stats("ext-idle"), Some((true, 1, 0)));

        // Releasing port & in-flight op allows them to hibernate on next sweep.
        sw.dec_ports("ext-port");
        sw.dec_in_flight("ext-inflight");
        let hibernated2 = sw.collect_idle_to_hibernate(t0 + Duration::from_secs(31));
        assert_eq!(
            hibernated2,
            vec!["ext-inflight".to_string(), "ext-port".to_string()]
        );

        // Transparent revival on next event.
        assert!(sw.touch("ext-idle", t0 + Duration::from_secs(32)));
        assert!(!sw.is_hibernated("ext-idle"));
        assert_eq!(sw.stats("ext-idle"), Some((false, 1, 1)));
        assert!(!sw.touch("ext-idle", t0 + Duration::from_secs(33)));

        assert!(sw.unregister("ext-idle"));
        assert_eq!(sw.stats("ext-idle"), None);
    }
}
