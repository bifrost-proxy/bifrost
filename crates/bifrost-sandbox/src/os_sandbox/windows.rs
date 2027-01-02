//! Windows kernel hard sandbox:
//! 1. AppContainer (zero capabilities via `STARTUPINFOEXW` +
//!    `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`)
//! 2. Job Object (`JOB_OBJECT_LIMIT_PROCESS_MEMORY` = 512 MiB,
//!    `JOB_OBJECT_LIMIT_ACTIVE_PROCESS` = 1, `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`,
//!    `JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION`, full UI restrictions)
//! 3. Process Mitigation Policies (`WIN32K_SYSTEM_CALL_DISABLE`, `STRICT_HANDLE_CHECKS`,
//!    `EXTENSION_POINT_DISABLE`, `PROHIBIT_DYNAMIC_CODE`, `FONT_DISABLE`,
//!    `IMAGE_LOAD_NO_REMOTE`, `IMAGE_LOAD_NO_LOW_LABEL`, `CHILD_PROCESS_RESTRICTED`)
//! 4. Explicit `auto`-mode degradation: when directory/binary ACL prevents AppContainer launch,
//!    fall back to Restricted Token (Untrusted or Low Mandatory Integrity Level) + Job Object +
//!    Process Mitigation Policies and record the exact degradation reason. In `strict` mode,
//!    fail closed without degrading.

use super::{
    OsIsolationMode, OsIsolationReport, ParentIsolationHint, SpawnedChild, SpawnedWorker,
    WorkerStdin, WorkerStdout, FORWARDED_ENV_VARS, OS_ISOLATION_ENV, PARENT_ISOLATION_ENV,
    WORKER_MEMORY_LIMIT_BYTES,
};
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, RawHandle};
use std::os::windows::process::ExitStatusExt;
use std::path::Path;
use std::process::ExitStatus;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, SetHandleInformation, ERROR_ALREADY_EXISTS, HANDLE,
    HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, STILL_ACTIVE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
    AllocateAndInitializeSid, CreateRestrictedToken, FreeSid, GetSidSubAuthority,
    GetSidSubAuthorityCount, GetTokenInformation, SetTokenInformation, TokenIntegrityLevel,
    TokenIsAppContainer, DISABLE_MAX_PRIVILEGE, PSID, SANDBOX_INERT, SECURITY_ATTRIBUTES,
    SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES, SID_IDENTIFIER_AUTHORITY, TOKEN_ADJUST_DEFAULT,
    TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicUIRestrictions,
    JobObjectExtendedLimitInformation, SetInformationJobObject, JOBOBJECT_BASIC_UI_RESTRICTIONS,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_UILIMIT_DESKTOP,
    JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
    JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD,
    JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess,
    GetExitCodeProcess, GetProcessMitigationPolicy, InitializeProcThreadAttributeList,
    OpenProcessToken, ProcessChildProcessPolicy, ProcessStrictHandleCheckPolicy,
    ProcessSystemCallDisablePolicy, ResumeThread, SetProcessMitigationPolicy, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    DETACHED_PROCESS, EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};
use windows_sys::Win32::System::WindowsProgramming::PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;

const APPCONTAINER_PROFILE_NAME: &str = "Bifrost.QuickJS.Sandbox.v1";
const APPCONTAINER_DISPLAY_NAME: &str = "Bifrost QuickJS Sandbox";
const APPCONTAINER_DESCRIPTION: &str = "Zero-capability AppContainer for Bifrost QuickJS workers";

// Standard Windows SDK winbase.h mitigation policy bitmasks applied at process creation.
// Because `bifrost.exe` delay-loads `user32.dll`/`gdi32.dll`, Win32k system calls can
// be disabled from process creation time even in headless Session 0 services/CI.
const MITIGATION_STRICT_HANDLE_CHECKS_ALWAYS_ON: u64 = 1u64 << 24;
const MITIGATION_WIN32K_SYSTEM_CALL_DISABLE_ALWAYS_ON: u64 = 1u64 << 28;
const MITIGATION_EXTENSION_POINT_DISABLE_ALWAYS_ON: u64 = 1u64 << 32;
const MITIGATION_PROHIBIT_DYNAMIC_CODE_ALWAYS_ON: u64 = 1u64 << 36;
const MITIGATION_FONT_DISABLE_ALWAYS_ON: u64 = 1u64 << 48;
const MITIGATION_IMAGE_LOAD_NO_REMOTE_ALWAYS_ON: u64 = 1u64 << 52;
const MITIGATION_IMAGE_LOAD_NO_LOW_LABEL_ALWAYS_ON: u64 = 1u64 << 56;

const WORKER_CREATION_MITIGATION_POLICY: u64 = MITIGATION_STRICT_HANDLE_CHECKS_ALWAYS_ON
    | MITIGATION_WIN32K_SYSTEM_CALL_DISABLE_ALWAYS_ON
    | MITIGATION_EXTENSION_POINT_DISABLE_ALWAYS_ON
    | MITIGATION_PROHIBIT_DYNAMIC_CODE_ALWAYS_ON
    | MITIGATION_FONT_DISABLE_ALWAYS_ON
    | MITIGATION_IMAGE_LOAD_NO_REMOTE_ALWAYS_ON
    | MITIGATION_IMAGE_LOAD_NO_LOW_LABEL_ALWAYS_ON;

const SE_GROUP_INTEGRITY: u32 = 0x0000_0020;
const SECURITY_MANDATORY_UNTRUSTED_RID: u32 = 0x0000_0000;
const SECURITY_MANDATORY_LOW_RID: u32 = 0x0000_1000;
const SECURITY_MANDATORY_MEDIUM_RID: u32 = 0x0000_2000;

fn to_wide_null(s: &OsStr) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_wide().collect();
    v.push(0);
    v
}

fn str_wide_null(s: &str) -> Vec<u16> {
    to_wide_null(OsStr::new(s))
}

fn quote_win_arg(arg: &OsStr) -> Vec<u16> {
    let s = arg.to_string_lossy();
    let needs_quotes = s.is_empty() || s.chars().any(|c| c == ' ' || c == '\t' || c == '"');
    if !needs_quotes {
        return arg.encode_wide().collect();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for ch in s.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    OsStr::new(&out).encode_wide().collect()
}

fn build_command_line(executable: &Path, worker_arg: &str, worker_kind: &str) -> Vec<u16> {
    let mut cmd = quote_win_arg(executable.as_os_str());
    cmd.push(b' ' as u16);
    cmd.extend(quote_win_arg(OsStr::new(worker_arg)));
    cmd.push(b' ' as u16);
    cmd.extend(quote_win_arg(OsStr::new(worker_kind)));
    cmd.push(0);
    cmd
}

fn build_env_block(entries: &[(String, String)]) -> Vec<u16> {
    let mut sorted = entries.to_vec();
    sorted.sort_by_key(|a| a.0.to_ascii_uppercase());
    let mut block = Vec::new();
    for (k, v) in sorted {
        block.extend(OsStr::new(&k).encode_wide());
        block.push(b'=' as u16);
        block.extend(OsStr::new(&v).encode_wide());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

fn collect_worker_env(
    mode: OsIsolationMode,
    hint: Option<&ParentIsolationHint>,
    for_appcontainer: bool,
) -> Vec<(String, String)> {
    let mut env = Vec::new();
    for name in FORWARDED_ENV_VARS {
        if let Some(value) = std::env::var_os(name) {
            if let Some(text) = value.to_str() {
                env.push(((*name).to_string(), text.to_string()));
            }
        }
    }
    if for_appcontainer {
        // kernelbase!BasepAppContainerEnvironmentExtension queries LOCALAPPDATA /
        // USERPROFILE in lpEnvironment so it can remap them to the AppContainer's
        // isolated package directory; missing them causes ERROR_ENVVAR_NOT_FOUND (203).
        for name in ["LOCALAPPDATA", "USERPROFILE", "SystemDrive"] {
            if let Some(value) = std::env::var_os(name) {
                if let Some(text) = value.to_str() {
                    env.push((name.to_string(), text.to_string()));
                }
            }
        }
    }
    env.push((OS_ISOLATION_ENV.to_string(), mode.as_str().to_string()));
    if let Some(hint) = hint {
        if let Ok(json) = serde_json::to_string(hint) {
            env.push((PARENT_ISOLATION_ENV.to_string(), json));
        }
    }
    env
}

struct OwnedHandle(HANDLE);
impl OwnedHandle {
    fn raw(&self) -> HANDLE {
        self.0
    }
    fn into_raw(self) -> HANDLE {
        let h = self.0;
        std::mem::forget(self);
        h
    }
}
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct OwnedSid(PSID);
impl Drop for OwnedSid {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { FreeSid(self.0) };
        }
    }
}

struct ProcThreadAttrList {
    buf: Vec<u8>,
}

impl ProcThreadAttrList {
    fn new(attr_count: u32) -> io::Result<Self> {
        let mut size: usize = 0;
        unsafe { InitializeProcThreadAttributeList(null_mut(), attr_count, 0, &mut size) };
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0u8; size];
        let ok = unsafe {
            InitializeProcThreadAttributeList(
                buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST,
                attr_count,
                0,
                &mut size,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { buf })
    }

    fn as_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST
    }

    unsafe fn update(
        &mut self,
        attribute: usize,
        value: *const core::ffi::c_void,
        size: usize,
    ) -> io::Result<()> {
        let ok =
            UpdateProcThreadAttribute(self.as_ptr(), 0, attribute, value, size, null_mut(), null());
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for ProcThreadAttrList {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
    }
}

pub(crate) struct WinWorkerProcess {
    process: OwnedHandle,
    _job: Option<OwnedHandle>,
    pid: u32,
}

// Win32 process/job handles are kernel objects safe to move/use across threads
// under the Supervised mutex.
unsafe impl Send for WinWorkerProcess {}

impl WinWorkerProcess {
    pub(crate) fn id(&self) -> u32 {
        self.pid
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let rc = unsafe { WaitForSingleObject(self.process.raw(), 0) };
        if rc == WAIT_TIMEOUT {
            return Ok(None);
        }
        if rc != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        let mut code: u32 = 0;
        if unsafe { GetExitCodeProcess(self.process.raw(), &mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if code == STILL_ACTIVE as u32 {
            return Ok(None);
        }
        Ok(Some(ExitStatus::from_raw(code)))
    }

    pub(crate) fn kill(&mut self) -> io::Result<()> {
        let ok = unsafe { TerminateProcess(self.process.raw(), 1) };
        if ok == 0 {
            // Process may already have exited; treat as non-fatal if already signaled.
            if matches!(self.try_wait(), Ok(Some(_))) {
                return Ok(());
            }
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        let rc = unsafe { WaitForSingleObject(self.process.raw(), INFINITE) };
        if rc != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        let mut code: u32 = 0;
        if unsafe { GetExitCodeProcess(self.process.raw(), &mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ExitStatus::from_raw(code))
    }
}

fn create_stdio_pipes() -> io::Result<(
    OwnedHandle, // stdin_write (parent)
    OwnedHandle, // stdin_read (child, inheritable)
    OwnedHandle, // stdout_read (parent)
    OwnedHandle, // stdout_write (child, inheritable)
    OwnedHandle, // stderr_nul (child, inheritable)
)> {
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 0,
    };
    let mut stdin_r: HANDLE = null_mut();
    let mut stdin_w: HANDLE = null_mut();
    if unsafe { CreatePipe(&mut stdin_r, &mut stdin_w, &sa, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let stdin_r = OwnedHandle(stdin_r);
    let stdin_w = OwnedHandle(stdin_w);

    let mut stdout_r: HANDLE = null_mut();
    let mut stdout_w: HANDLE = null_mut();
    if unsafe { CreatePipe(&mut stdout_r, &mut stdout_w, &sa, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let stdout_r = OwnedHandle(stdout_r);
    let stdout_w = OwnedHandle(stdout_w);

    let nul_path = str_wide_null("NUL");
    let sa_inherit = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 1,
    };
    let stderr_nul = unsafe {
        CreateFileW(
            nul_path.as_ptr(),
            FILE_GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &sa_inherit,
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if stderr_nul == INVALID_HANDLE_VALUE || stderr_nul.is_null() {
        return Err(io::Error::last_os_error());
    }
    let stderr_nul = OwnedHandle(stderr_nul);

    for h in [stdin_r.raw(), stdout_w.raw(), stderr_nul.raw()] {
        if unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }

    Ok((stdin_w, stdin_r, stdout_r, stdout_w, stderr_nul))
}

fn create_sandbox_job() -> io::Result<OwnedHandle> {
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = OwnedHandle(job);

    let mut ext: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    ext.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_PROCESS_MEMORY
        | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
    ext.BasicLimitInformation.ActiveProcessLimit = 1;
    ext.ProcessMemoryLimit = WORKER_MEMORY_LIMIT_BYTES;
    if unsafe {
        SetInformationJobObject(
            job.raw(),
            JobObjectExtendedLimitInformation,
            &ext as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
        UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
            | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
            | JOB_OBJECT_UILIMIT_EXITWINDOWS
            | JOB_OBJECT_UILIMIT_GLOBALATOMS
            | JOB_OBJECT_UILIMIT_HANDLES
            | JOB_OBJECT_UILIMIT_READCLIPBOARD
            | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
            | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
    };
    if unsafe {
        SetInformationJobObject(
            job.raw(),
            JobObjectBasicUIRestrictions,
            &ui as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    Ok(job)
}

fn ensure_appcontainer_sid() -> io::Result<OwnedSid> {
    let name = str_wide_null(APPCONTAINER_PROFILE_NAME);
    let display = str_wide_null(APPCONTAINER_DISPLAY_NAME);
    let desc = str_wide_null(APPCONTAINER_DESCRIPTION);
    let mut sid: PSID = null_mut();
    let hr = unsafe {
        CreateAppContainerProfile(
            name.as_ptr(),
            display.as_ptr(),
            desc.as_ptr(),
            null(),
            0,
            &mut sid,
        )
    };
    let hresult_already_exists = (0x8007_0000u32 | ERROR_ALREADY_EXISTS) as i32;
    if hr == 0 && !sid.is_null() {
        return Ok(OwnedSid(sid));
    }
    if hr == hresult_already_exists {
        let mut derived: PSID = null_mut();
        let hr2 = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut derived) };
        if hr2 == 0 && !derived.is_null() {
            return Ok(OwnedSid(derived));
        }
        return Err(io::Error::other(format!(
            "DeriveAppContainerSidFromAppContainerName failed: HRESULT 0x{:08x}",
            hr2 as u32
        )));
    }
    Err(io::Error::other(format!(
        "CreateAppContainerProfile failed: HRESULT 0x{:08x}",
        hr as u32
    )))
}

fn create_restricted_token(integrity_rid: u32) -> io::Result<OwnedHandle> {
    let mut current_token: HANDLE = null_mut();
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
            &mut current_token,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let current_token = OwnedHandle(current_token);

    let mut restricted: HANDLE = null_mut();
    if unsafe {
        CreateRestrictedToken(
            current_token.raw(),
            DISABLE_MAX_PRIVILEGE | SANDBOX_INERT,
            0,
            null(),
            0,
            null(),
            0,
            null(),
            &mut restricted,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let restricted = OwnedHandle(restricted);

    // Lower Mandatory Integrity Level (Untrusted or Low) so the worker cannot
    // write to any Medium+ integrity object (files, registry, processes, UI).
    let authority = SID_IDENTIFIER_AUTHORITY {
        Value: [0, 0, 0, 0, 0, 16], // SECURITY_MANDATORY_LABEL_AUTHORITY
    };
    let mut label_sid: PSID = null_mut();
    if unsafe {
        AllocateAndInitializeSid(
            &authority,
            1,
            integrity_rid,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            &mut label_sid,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let label_sid = OwnedSid(label_sid);
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: label_sid.0,
            Attributes: SE_GROUP_INTEGRITY,
        },
    };
    if unsafe {
        SetTokenInformation(
            restricted.raw(),
            TokenIntegrityLevel,
            &label as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    Ok(restricted)
}

enum LaunchStrategy<'a> {
    Off,
    AppContainer(&'a OwnedSid),
    RestrictedToken(&'a OwnedHandle),
}

fn spawn_with_strategy(
    executable: &Path,
    worker_arg: &str,
    worker_kind: &str,
    mode: OsIsolationMode,
    strategy: LaunchStrategy<'_>,
    hint: Option<ParentIsolationHint>,
) -> io::Result<SpawnedWorker> {
    let (stdin_w, stdin_r, stdout_r, stdout_w, stderr_nul) = create_stdio_pipes()?;
    let mut handle_list: [HANDLE; 3] = [stdin_r.raw(), stdout_w.raw(), stderr_nul.raw()];
    let mut mitigation_policy: u64 = WORKER_CREATION_MITIGATION_POLICY;
    let mut child_process_policy: u32 = PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;
    let mut security_caps = match strategy {
        LaunchStrategy::AppContainer(sid) => Some(SECURITY_CAPABILITIES {
            AppContainerSid: sid.0,
            Capabilities: null_mut(),
            CapabilityCount: 0,
            Reserved: 0,
        }),
        _ => None,
    };

    let attr_count = match strategy {
        LaunchStrategy::Off => 1,
        LaunchStrategy::RestrictedToken(_) => 3,
        LaunchStrategy::AppContainer(_) => 4,
    };
    let mut attrs = ProcThreadAttrList::new(attr_count)
        .map_err(|e| io::Error::new(e.kind(), format!("InitializeProcThreadAttributeList: {e}")))?;
    unsafe {
        attrs
            .update(
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handle_list.as_mut_ptr() as *const core::ffi::c_void,
                std::mem::size_of_val(&handle_list),
            )
            .map_err(|e| io::Error::new(e.kind(), format!("UpdateAttr(HANDLE_LIST): {e}")))?;
        if !matches!(strategy, LaunchStrategy::Off) {
            attrs
                .update(
                    PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY as usize,
                    &mut mitigation_policy as *mut u64 as *const core::ffi::c_void,
                    std::mem::size_of::<u64>(),
                )
                .map_err(|e| {
                    io::Error::new(e.kind(), format!("UpdateAttr(MITIGATION_POLICY): {e}"))
                })?;
            attrs
                .update(
                    PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY as usize,
                    &mut child_process_policy as *mut u32 as *const core::ffi::c_void,
                    std::mem::size_of::<u32>(),
                )
                .map_err(|e| {
                    io::Error::new(e.kind(), format!("UpdateAttr(CHILD_PROCESS_POLICY): {e}"))
                })?;
        }
        if let Some(ref mut caps) = security_caps {
            attrs
                .update(
                    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                    caps as *mut SECURITY_CAPABILITIES as *const core::ffi::c_void,
                    std::mem::size_of::<SECURITY_CAPABILITIES>(),
                )
                .map_err(|e| {
                    io::Error::new(e.kind(), format!("UpdateAttr(SECURITY_CAPABILITIES): {e}"))
                })?;
        }
    }

    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = stdin_r.raw();
    startup.StartupInfo.hStdOutput = stdout_w.raw();
    startup.StartupInfo.hStdError = stderr_nul.raw();
    startup.lpAttributeList = attrs.as_ptr();

    let app_wide = to_wide_null(executable.as_os_str());
    let mut cmd_wide = build_command_line(executable, worker_arg, worker_kind);
    let for_appcontainer = matches!(strategy, LaunchStrategy::AppContainer(_));
    let env_entries = collect_worker_env(mode, hint.as_ref(), for_appcontainer);
    let env_block = build_env_block(&env_entries);
    // Use SystemRoot as child CWD so an inaccessible parent working directory
    // never prevents AppContainer or Low-Integrity process startup.
    let cwd_wide = std::env::var_os("SystemRoot").map(|v| to_wide_null(&v));
    let cwd_ptr = cwd_wide.as_ref().map_or(null(), |v| v.as_ptr());

    // Use DETACHED_PROCESS (not CREATE_NO_WINDOW) so kernelbase does not attempt
    // to spawn a hidden `conhost.exe` child, which would be blocked by
    // `PROCESS_CREATION_CHILD_PROCESS_RESTRICTED` with STATUS_DLL_INIT_FAILED.
    let flags = DETACHED_PROCESS
        | EXTENDED_STARTUPINFO_PRESENT
        | CREATE_UNICODE_ENVIRONMENT
        | if matches!(strategy, LaunchStrategy::Off) {
            0
        } else {
            CREATE_SUSPENDED
        };

    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let created = match strategy {
        LaunchStrategy::Off | LaunchStrategy::AppContainer(_) => unsafe {
            CreateProcessW(
                app_wide.as_ptr(),
                cmd_wide.as_mut_ptr(),
                null(),
                null(),
                1,
                flags,
                env_block.as_ptr() as *const core::ffi::c_void,
                cwd_ptr,
                &startup.StartupInfo,
                &mut pi,
            )
        },
        LaunchStrategy::RestrictedToken(token) => unsafe {
            CreateProcessAsUserW(
                token.raw(),
                app_wide.as_ptr(),
                cmd_wide.as_mut_ptr(),
                null(),
                null(),
                1,
                flags,
                env_block.as_ptr() as *const core::ffi::c_void,
                cwd_ptr,
                &startup.StartupInfo,
                &mut pi,
            )
        },
    };
    if created == 0 {
        let e = io::Error::last_os_error();
        let api = match strategy {
            LaunchStrategy::RestrictedToken(_) => "CreateProcessAsUserW",
            _ => "CreateProcessW",
        };
        return Err(io::Error::new(e.kind(), format!("{api}: {e}")));
    }

    let process = OwnedHandle(pi.hProcess);
    let thread = OwnedHandle(pi.hThread);
    // Close parent copies of child stdio handles immediately.
    drop(stdin_r);
    drop(stdout_w);
    drop(stderr_nul);

    let job = if !matches!(strategy, LaunchStrategy::Off) {
        let job = create_sandbox_job()
            .map_err(|e| io::Error::new(e.kind(), format!("create_sandbox_job: {e}")))?;
        if unsafe { AssignProcessToJobObject(job.raw(), process.raw()) } == 0 {
            let err = io::Error::last_os_error();
            unsafe { TerminateProcess(process.raw(), 1) };
            return Err(io::Error::new(
                err.kind(),
                format!("AssignProcessToJobObject: {err}"),
            ));
        }
        if unsafe { ResumeThread(thread.raw()) } == u32::MAX {
            let err = io::Error::last_os_error();
            unsafe { TerminateProcess(process.raw(), 1) };
            return Err(io::Error::new(err.kind(), format!("ResumeThread: {err}")));
        }
        Some(job)
    } else {
        None
    };
    drop(thread);

    let stdin = unsafe { File::from_raw_handle(stdin_w.into_raw() as RawHandle) };
    let stdout = unsafe { File::from_raw_handle(stdout_r.into_raw() as RawHandle) };

    Ok(SpawnedWorker {
        child: SpawnedChild::Win(WinWorkerProcess {
            process,
            _job: job,
            pid: pi.dwProcessId,
        }),
        stdin: WorkerStdin::File(stdin),
        stdout: WorkerStdout::File(stdout),
        parent_hint: hint,
    })
}

pub(super) fn spawn_worker_process(
    executable: &Path,
    worker_arg: &str,
    worker_kind: &str,
    mode: OsIsolationMode,
) -> io::Result<SpawnedWorker> {
    if mode == OsIsolationMode::Off {
        return spawn_with_strategy(
            executable,
            worker_arg,
            worker_kind,
            mode,
            LaunchStrategy::Off,
            None,
        );
    }

    let appcontainer_attempt =
        if std::env::var_os("BIFROST_SANDBOX_TEST_FAIL_APPCONTAINER").is_some_and(|v| v == "1") {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "simulated AppContainer directory ACL failure (os error 5)",
            ))
        } else {
            ensure_appcontainer_sid().and_then(|sid| {
                let hint = ParentIsolationHint {
                    mechanisms: vec![
                        "appcontainer".to_string(),
                        "job_object".to_string(),
                        "process_mitigation".to_string(),
                    ],
                    degraded: false,
                    degradation_reason: None,
                };
                spawn_with_strategy(
                    executable,
                    worker_arg,
                    worker_kind,
                    mode,
                    LaunchStrategy::AppContainer(&sid),
                    Some(hint),
                )
            })
        };

    match appcontainer_attempt {
        Ok(worker) => Ok(worker),
        Err(ac_err) => {
            if mode == OsIsolationMode::Strict {
                return Err(io::Error::new(
                    ac_err.kind(),
                    format!("Windows AppContainer launch failed in strict mode: {ac_err}"),
                ));
            }
            // Auto mode degradation: Restricted Token (Low Integrity so static
            // user32.dll DllMain succeeds before the worker disables Win32k) +
            // Job Object + Process Mitigation Policies.
            let label = "restricted_token_low";
            let reason = format!(
                "AppContainer unavailable ({ac_err}); degraded to {label} + job_object + process_mitigation"
            );
            let hint = ParentIsolationHint {
                mechanisms: vec![
                    label.to_string(),
                    "job_object".to_string(),
                    "process_mitigation".to_string(),
                ],
                degraded: true,
                degradation_reason: Some(reason),
            };
            match create_restricted_token(SECURITY_MANDATORY_LOW_RID).and_then(|tok| {
                spawn_with_strategy(
                    executable,
                    worker_arg,
                    worker_kind,
                    mode,
                    LaunchStrategy::RestrictedToken(&tok),
                    Some(hint),
                )
            }) {
                Ok(worker) => {
                    tracing::warn!(
                        error = %ac_err,
                        fallback = label,
                        "Windows AppContainer failed; degraded sandbox worker to restricted token"
                    );
                    Ok(worker)
                }
                Err(e) => Err(io::Error::other(format!(
                    "Windows sandbox spawn failed (AppContainer: {ac_err}; RestrictedToken: {e})"
                ))),
            }
        }
    }
}

fn query_self_token_isolation() -> (bool, Option<u32>) {
    let mut token: HANDLE = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return (false, None);
    }
    let token = OwnedHandle(token);

    let mut is_ac: u32 = 0;
    let mut returned: u32 = 0;
    let appcontainer = unsafe {
        GetTokenInformation(
            token.raw(),
            TokenIsAppContainer,
            &mut is_ac as *mut u32 as *mut core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
            &mut returned,
        ) != 0
            && is_ac != 0
    };

    let mut needed: u32 = 0;
    unsafe {
        GetTokenInformation(token.raw(), TokenIntegrityLevel, null_mut(), 0, &mut needed);
    }
    let integrity_rid = if needed > 0 {
        let mut buf = vec![0u8; needed as usize];
        let ok = unsafe {
            GetTokenInformation(
                token.raw(),
                TokenIntegrityLevel,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                needed,
                &mut needed,
            )
        };
        if ok != 0 {
            let label = unsafe { &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL) };
            if !label.Label.Sid.is_null() {
                unsafe {
                    let count = *GetSidSubAuthorityCount(label.Label.Sid);
                    if count > 0 {
                        Some(*GetSidSubAuthority(label.Label.Sid, (count - 1) as u32))
                    } else {
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    (appcontainer, integrity_rid)
}

fn query_self_mitigations() -> bool {
    let mut child_flags: u32 = 0;
    let mut syscall_flags: u32 = 0;
    let mut handle_flags: u32 = 0;
    let ok_child = unsafe {
        GetProcessMitigationPolicy(
            GetCurrentProcess(),
            ProcessChildProcessPolicy,
            &mut child_flags as *mut u32 as *mut core::ffi::c_void,
            std::mem::size_of::<u32>(),
        ) != 0
            && (child_flags & 1) != 0
    };
    let ok_sys = unsafe {
        GetProcessMitigationPolicy(
            GetCurrentProcess(),
            ProcessSystemCallDisablePolicy,
            &mut syscall_flags as *mut u32 as *mut core::ffi::c_void,
            std::mem::size_of::<u32>(),
        ) != 0
            && (syscall_flags & 1) != 0
    };
    let ok_handle = unsafe {
        GetProcessMitigationPolicy(
            GetCurrentProcess(),
            ProcessStrictHandleCheckPolicy,
            &mut handle_flags as *mut u32 as *mut core::ffi::c_void,
            std::mem::size_of::<u32>(),
        ) != 0
            && (handle_flags & 1) != 0
    };
    ok_child || ok_sys || ok_handle
}

pub(super) fn apply_worker_sandbox(mode: OsIsolationMode) -> io::Result<OsIsolationReport> {
    // Enable DisableWin32kSystemCalls now that static DLL initialization (e.g.
    // user32.dll/gdi32.dll DllMain) is complete and before any JS executes.
    let mut win32k_disabled = false;
    let win32k_policy: u32 = 1; // DisallowWin32kSystemCalls = 1
    if unsafe {
        SetProcessMitigationPolicy(
            ProcessSystemCallDisablePolicy,
            &win32k_policy as *const u32 as *const core::ffi::c_void,
            std::mem::size_of::<u32>(),
        )
    } != 0
    {
        win32k_disabled = true;
    }

    // On Windows the primary token/job/creation mitigations are applied by the
    // parent at CreateProcess time. Verify live kernel state from inside the worker.
    let hint: Option<ParentIsolationHint> = std::env::var(PARENT_ISOLATION_ENV)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok());

    let (is_appcontainer, integrity_rid) = query_self_token_isolation();
    let has_mitigations = query_self_mitigations() || win32k_disabled;

    let mut mechanisms = Vec::new();
    if is_appcontainer {
        mechanisms.push("appcontainer".to_string());
    } else if let Some(rid) = integrity_rid {
        if rid == SECURITY_MANDATORY_UNTRUSTED_RID {
            mechanisms.push("restricted_token_untrusted".to_string());
        } else if rid <= SECURITY_MANDATORY_LOW_RID {
            mechanisms.push("restricted_token_low".to_string());
        } else if rid < SECURITY_MANDATORY_MEDIUM_RID {
            mechanisms.push(format!("restricted_token_rid_{rid}"));
        }
    }

    if hint
        .as_ref()
        .is_some_and(|h| h.mechanisms.iter().any(|m| m == "job_object"))
    {
        mechanisms.push("job_object".to_string());
    }
    if has_mitigations {
        mechanisms.push("process_mitigation".to_string());
    }

    let active = is_appcontainer
        || integrity_rid.is_some_and(|rid| rid <= SECURITY_MANDATORY_LOW_RID)
        || has_mitigations;
    let degraded = hint.as_ref().is_some_and(|h| h.degraded) || (!is_appcontainer && active);
    let degradation_reason = hint.and_then(|h| h.degradation_reason).or_else(|| {
        if !is_appcontainer && mode != OsIsolationMode::Off {
            Some("worker started outside AppContainer (direct launch or ACL fallback)".into())
        } else {
            None
        }
    });

    if mode == OsIsolationMode::Strict && (!is_appcontainer || !has_mitigations) {
        return Err(io::Error::other(format!(
            "Windows strict OS isolation verification failed (appcontainer={is_appcontainer}, mitigations={has_mitigations}, last_error={})",
            unsafe { GetLastError() }
        )));
    }

    if mechanisms.is_empty() {
        mechanisms.push("none".to_string());
    }

    Ok(OsIsolationReport {
        platform: "windows".to_string(),
        requested_mode: mode,
        active,
        degraded,
        mechanisms,
        degradation_reason,
    })
}
