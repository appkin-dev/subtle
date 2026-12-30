//! What differs between systems: opening things, error boxes, child processes without
//! windows that end with Subtle, the graphics card, full-screen apps and the user's
//! languages.

use std::process::Command;
use std::sync::OnceLock;

/// A Linux desktop where no app sees another's keys or types into it.
pub fn wayland() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

/// This program, as a desktop's shortcut runs it (Wayland): an AppImage's own path, not
/// that of its contents, which are there only while it runs.
pub fn program() -> Option<String> {
    std::env::var_os("APPIMAGE")
        .map(|p| p.to_string_lossy().to_string())
        .or_else(|| std::env::current_exe().ok().map(|p| p.to_string_lossy().to_string()))
}

/// No console window for a console program started by this one.
pub fn no_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// Processor cores this program may use, a core's second thread not counted: arithmetic
/// gains nothing from it.
pub fn cores() -> usize {
    num_cpus::get_physical().min(std::thread::available_parallelism().map_or(usize::MAX, |n| n.get())).max(1)
}

/// Open a file, a folder or a mailto:/https: address in the user's own app for it.
pub fn open_path(target: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let done = unsafe { ShellExecuteW(None, &HSTRING::from("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL) };
        if done.0 as isize <= 32 {
            return Err(format!("Windows could not open {target}"));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        Command::new(opener)
            .arg(target)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("{opener}: {e}"))
    }
}

/// A message box: the only way an app without a console can say it failed to start.
pub fn alert(text: &str) {
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};
        unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("Subtle"), MB_ICONERROR) };
    }
    #[cfg(not(windows))]
    eprintln!("{text}");
}

/// Console modes of a window program (Windows): print to the console it was started
/// from, unless its output already goes somewhere (a pipe, a file).
pub fn attach_console() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Console::{AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE};
        let has_output = GetStdHandle(STD_OUTPUT_HANDLE).is_ok_and(|h| !h.is_invalid() && !h.0.is_null());
        if !has_output {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// Put `child` in a job object that kills it once the job's last handle closes, which
/// Windows does when Subtle ends, however it ends. A child that could outlive Subtle is
/// not run at all.
#[cfg(windows)]
pub fn tie_to_us(mut child: std::process::Child) -> Result<std::process::Child, String> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    static JOB: OnceLock<Result<usize, String>> = OnceLock::new();
    let job = JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(None, windows::core::PCWSTR::null()).map_err(|e| e.to_string())?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .map_err(|e| e.to_string())?;
        Ok(job.0 as usize) // kept open for as long as Subtle runs
    });
    let assigned = match job {
        Ok(job) => unsafe { AssignProcessToJobObject(HANDLE(*job as *mut _), HANDLE(child.as_raw_handle())).map_err(|e| e.to_string()) },
        Err(e) => Err(e.clone()),
    };
    if let Err(e) = assigned {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("could not tie llama-server to Subtle: {e}"));
    }
    Ok(child)
}

/// The window the user is in is a game, a video or a slideshow filling its screen:
/// Windows says one runs (what silences notifications), and it is this window, not one
/// on another monitor.
pub fn full_screen() -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
        use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN};
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect};
        let Ok(state) = SHQueryUserNotificationState() else { return false };
        if ![QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, QUNS_PRESENTATION_MODE].contains(&state) {
            return false;
        }
        let window = GetForegroundWindow();
        if window.0.is_null() {
            return false;
        }
        let mut rect = RECT::default();
        if GetWindowRect(window, &mut rect).is_err() {
            return false;
        }
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut info).as_bool() {
            return false;
        }
        let screen = info.rcMonitor;
        (rect.left, rect.top, rect.right, rect.bottom) == (screen.left, screen.top, screen.right, screen.bottom)
    }
    #[cfg(not(windows))]
    false
}

// ---- the graphics card and the user's languages -------------------------------

const GIB: u64 = 1 << 30;
/// integrated graphics report a few hundred MB of their own memory at most
const DISCRETE: u64 = 2 * GIB;

/// The graphics card with the most memory of its own: (name, bytes, or None where they
/// are not known), from DXGI on Windows. None without one (a software adapter does not
/// count). Apple's chips share the Mac's memory: the two thirds of it Metal may take.
pub fn gpu() -> Option<(String, Option<u64>)> {
    static FOUND: OnceLock<Option<(String, Option<u64>)>> = OnceLock::new();
    FOUND.get_or_init(find_gpu).clone()
}

#[cfg(windows)]
fn find_gpu() -> Option<(String, Option<u64>)> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut best: Option<(String, Option<u64>)> = None;
        for i in 0..16 {
            let Ok(adapter) = factory.EnumAdapters1(i) else { break }; // DXGI_ERROR_NOT_FOUND after the last one
            let Ok(desc) = adapter.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let memory = desc.DedicatedVideoMemory as u64;
            if best.as_ref().is_none_or(|(_, m)| memory > m.unwrap_or(0)) {
                let end = desc.Description.iter().position(|c| *c == 0).unwrap_or(desc.Description.len());
                best = Some((String::from_utf16_lossy(&desc.Description[..end]), Some(memory)));
            }
        }
        best
    }
}

#[cfg(target_os = "macos")]
fn find_gpu() -> Option<(String, Option<u64>)> {
    if std::env::consts::ARCH != "aarch64" {
        return None;
    }
    let name = run(&["sysctl", "-n", "machdep.cpu.brand_string"]);
    let memory = run(&["sysctl", "-n", "hw.memsize"]).parse::<u64>().unwrap_or(0) * 2 / 3;
    Some((name, Some(memory)))
}

#[cfg(target_os = "linux")]
fn find_gpu() -> Option<(String, Option<u64>)> {
    // NVIDIA's driver tells its cards, the kernel AMD's. Of Intel's cards, and NVIDIA's
    // under the open driver, nothing tells the memory: None.
    let mut found: Vec<(String, Option<u64>)> = Vec::new();
    for line in run(&["nvidia-smi", "--query-gpu=name,memory.total", "--format=csv,noheader,nounits"]).lines() {
        if let Some((name, mib)) = line.rsplit_once(',') {
            if let Ok(mib) = mib.trim().parse::<u64>() {
                found.push((name.trim().to_string(), Some(mib << 20)));
            }
        }
    }
    let cards: Vec<std::path::PathBuf> = std::fs::read_dir("/sys/class/drm")
        .map(|d| d.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("card"))).collect())
        .unwrap_or_default();
    for card in &cards {
        if let Ok(text) = std::fs::read_to_string(card.join("device/mem_info_vram_total")) {
            if let Ok(bytes) = text.trim().parse::<u64>() {
                found.push(("AMD graphics".into(), Some(bytes)));
            }
        }
    }
    if found.is_empty() {
        for card in &cards {
            let Ok(vendor) = std::fs::read_to_string(card.join("device/vendor")) else { continue };
            match vendor.trim() {
                "0x10de" => return Some(("NVIDIA graphics".into(), None)),
                "0x8086" => {
                    // where the processor's own is
                    let slot = std::fs::canonicalize(card.join("device")).ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));
                    if slot.as_deref() != Some("0000:00:02.0") {
                        return Some(("Intel Arc graphics".into(), None));
                    }
                }
                _ => {}
            }
        }
    }
    found.into_iter().max_by_key(|(_, m)| m.unwrap_or(0))
}

#[cfg(not(windows))]
fn run(command: &[&str]) -> String {
    Command::new(command[0])
        .args(&command[1..])
        .stdin(std::process::Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// A computer with no graphics card of its own: integrated graphics, or none.
pub fn integrated_graphics() -> bool {
    match gpu() {
        None => true,
        Some((_, Some(memory))) => memory < DISCRETE,
        Some((_, None)) => false,
    }
}

/// The process, about to exit, ends with `code` before C++ takes its globals down: ggml
/// aborts ("quit unexpectedly") if a model is still on the Mac's graphics card then, and
/// one is after a meeting, or while another is being downloaded.
#[cfg(target_os = "macos")]
pub fn end_with(code: i32) {
    use std::sync::atomic::{AtomicI32, Ordering};
    static CODE: AtomicI32 = AtomicI32::new(0);
    extern "C" {
        fn atexit(end: extern "C" fn()) -> i32;
        fn _exit(code: i32) -> !;
    }
    extern "C" fn end() {
        unsafe { _exit(CODE.load(Ordering::SeqCst)) }
    }
    CODE.store(code, Ordering::SeqCst);
    unsafe { atexit(end) }; // the last one told of is the first to run
}

/// The languages the user set the computer up with, most wanted first ("ru-RU", "pl-PL",
/// "en-US"): on Windows its display languages, then those of its keyboard layouts.
pub fn preferred_languages() -> Vec<String> {
    #[cfg(windows)]
    unsafe {
        use windows::core::PWSTR;
        use windows::Win32::Globalization::{GetUserPreferredUILanguages, LCIDToLocaleName, MUI_LANGUAGE_NAME};
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayoutList, HKL};
        let mut found: Vec<String> = Vec::new();
        let (mut count, mut size) = (0u32, 0u32);
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut size).is_ok() && size > 0 {
            let mut names = vec![0u16; size as usize];
            if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, Some(PWSTR(names.as_mut_ptr())), &mut size).is_ok() {
                found.extend(String::from_utf16_lossy(&names).split('\0').filter(|n| !n.is_empty()).map(str::to_string));
            }
        }
        let mut layouts = [HKL::default(); 64];
        let n = GetKeyboardLayoutList(Some(&mut layouts)).max(0) as usize;
        for layout in &layouts[..n.min(64)] {
            let mut name = [0u16; 85]; // LOCALE_NAME_MAX_LENGTH
            let lcid = (layout.0 as usize & 0xFFFF) as u32;
            let len = LCIDToLocaleName(lcid, Some(&mut name), 0);
            if len > 1 {
                found.push(String::from_utf16_lossy(&name[..len as usize - 1]));
            }
        }
        let mut seen = std::collections::HashSet::new();
        found.retain(|n| seen.insert(n.clone()));
        found
    }
    #[cfg(target_os = "macos")]
    {
        let text = run(&["defaults", "read", "-g", "AppleLanguages"]);
        regex::Regex::new(r"[A-Za-z][\w-]+").map(|r| r.find_iter(&text).map(|m| m.as_str().to_string()).collect()).unwrap_or_default()
    }
    #[cfg(target_os = "linux")]
    {
        let lang = std::env::var("LANG").unwrap_or_default();
        let lang = lang.split('.').next().unwrap_or("").replace('_', "-");
        if lang.is_empty() || lang == "C" || lang == "POSIX" {
            Vec::new()
        } else {
            vec![lang]
        }
    }
}
