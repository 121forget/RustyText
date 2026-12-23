#![windows_subsystem = "windows"]
//! Optional editor jump executable. The host sends a single request on stdin.
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rustytext_core::location::{self, Location};
use rustytext_core::model::ConfigFile;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDCANCEL, IDYES, MB_ICONINFORMATION, MB_OK, MB_TOPMOST, MB_YESNOCANCEL,
};

#[derive(serde::Deserialize)]
struct Request {
    selection: String,
    origin: Option<(isize, String)>,
    project_path: String,
    editor_path: String,
    #[serde(default)]
    editor_auto_select: Option<bool>,
}

fn main() {
    if std::env::args().nth(1).as_deref() != Some("--jump-v1") {
        return;
    }
    let mut input = Vec::new();
    if io::stdin().take(65_537).read_to_end(&mut input).is_err() || input.len() > 65_536 {
        std::process::exit(2);
    }
    let Ok(request) = serde_json::from_slice::<Request>(&input) else {
        std::process::exit(2)
    };
    let mut config = ConfigFile::default();
    config.settings.editor_project_path = request.project_path;
    config.settings.editor_code_path = request.editor_path;
    config.settings.editor_auto_select = request.editor_auto_select;
    let code = match jump(&request.selection, request.origin, &config) {
        Ok(JumpOutcome::Opened) => 0,
        Ok(JumpOutcome::Cancelled) => 4,
        Err(JumpError::MissingConfig(message)) => {
            prompt(message, MB_OK);
            3
        }
        Err(JumpError::Message(message)) => {
            prompt(message, MB_OK);
            1
        }
    };
    std::process::exit(code);
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn app_id_for_window(hwnd: isize) -> Option<String> {
    use windows::core::{Owned, PWSTR};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let mut pid = 0;
    let mut buffer = [0u16; 4096];
    let mut size = buffer.len() as u32;
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        QueryFullProcessImageNameW(
            *process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut size,
        )
        .ok()?;
    }
    let raw = String::from_utf16(&buffer[..size as usize]).ok()?;
    let path = fs::canonicalize(&raw).unwrap_or_else(|_| PathBuf::from(raw));
    Some(
        path.to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_string(),
    )
}

static VS_PROBE: Mutex<()> = Mutex::new(());
const MAX_ANCESTORS: usize = 8;
const MAX_MARKER_ENTRIES: usize = 64;
const PROBE_WAIT: Duration = Duration::from_millis(400);

#[derive(Default)]
struct SourceContext {
    document: Option<PathBuf>,
    roots: Vec<PathBuf>,
}

enum JumpOutcome {
    Opened,
    Cancelled,
}

enum JumpError {
    /// Configuration needed before the jump can run (missing project or
    /// editor); the UI opens the editor settings card instead of a modal.
    MissingConfig(&'static str),
    Message(&'static str),
}

impl From<&'static str> for JumpError {
    fn from(message: &'static str) -> Self {
        JumpError::Message(message)
    }
}

fn prompt(message: &str, buttons: u32) -> i32 {
    let message = wide(message);
    let title = wide("跳到编辑器");
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            message.as_ptr(),
            title.as_ptr(),
            buttons | MB_TOPMOST | MB_ICONINFORMATION,
        )
    }
}

fn jump(
    selection: &str,
    origin: Option<(isize, String)>,
    config: &ConfigFile,
) -> Result<JumpOutcome, JumpError> {
    let location = location::parse(selection).ok_or(JumpError::Message(
        "请选中文件位置，例如 main.rs:42 或 src/main.rs:42:7。",
    ))?;
    let source = Path::new(location.path);
    let file = if source.is_absolute() {
        checked_file(source, None).ok_or(JumpError::Message("找不到该源文件。"))?
    } else {
        let context = origin
            .as_ref()
            .map_or_else(SourceContext::default, |(hwnd, app)| {
                source_context(*hwnd, app)
            });
        match automatic_candidates(&context, source).as_slice() {
            [] => match choose_project_file(source, config)? {
                Some(file) => file,
                None => return Ok(JumpOutcome::Cancelled),
            },
            [file] => file.clone(),
            files => match choose_candidate(None, files) {
                Some(file) => file,
                None => return Ok(JumpOutcome::Cancelled),
            },
        }
    };
    let (kind, editor) = find_editor(config, origin.as_ref())?;
    launch(kind, &editor, &file, &location).map_err(JumpError::Message)?;
    Ok(JumpOutcome::Opened)
}

fn choose_project_file(source: &Path, config: &ConfigFile) -> Result<Option<PathBuf>, JumpError> {
    let saved_root = config.settings.editor_project_path.trim();
    if saved_root.is_empty() {
        return Err(JumpError::MissingConfig(
            "未能从划词来源定位文件。请在常规设置中选择项目目录，或划选带盘符的完整路径。",
        ));
    }
    let root = fs::canonicalize(saved_root)
        .ok()
        .filter(|root| root.is_dir())
        .ok_or(JumpError::MissingConfig(
            "无法读取设置中的项目目录，请重新选择。",
        ))?;
    let candidates = resolve(&root, source)?;
    match candidates.as_slice() {
        [] => Err(JumpError::Message(
            "未在来源项目或手动设置的项目目录中找到该文件。请检查项目目录，或划选带目录的路径。",
        )),
        [file] => Ok(Some(file.clone())),
        files => Ok(choose_candidate(Some(&root), files)),
    }
}

fn local_drive_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    path.is_absolute()
        && matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
}

/// Check only exact paths under declared or inferred project roots. The manual
/// fallback alone retains the existing bounded recursive bare-name search.
fn automatic_candidates(context: &SourceContext, source: &Path) -> Vec<PathBuf> {
    let mut matches = Vec::new();
    for root in &context.roots {
        if local_drive_path(root) {
            if let Ok(root) = fs::canonicalize(root) {
                if local_drive_path(&root) {
                    add_candidate(&mut matches, &root, source);
                }
            }
        }
    }
    if !matches.is_empty() {
        return matches;
    }

    let Some(document) = context
        .document
        .as_deref()
        .filter(|path| local_drive_path(path))
    else {
        return matches;
    };
    let Some(document) = checked_file(document, None).filter(|path| local_drive_path(path)) else {
        return matches;
    };
    if source
        .file_name()
        .is_some_and(|name| source == Path::new(name))
        && document
            .file_name()
            .is_some_and(|name| file_matches(name, source.as_os_str()))
    {
        matches.push(document.clone());
    }
    let Some(parent) = document.parent() else {
        return matches;
    };
    for root in parent.ancestors().take(MAX_ANCESTORS) {
        if root.parent().is_none() {
            break;
        }
        if has_project_marker(root) {
            add_candidate(&mut matches, root, source);
        }
    }
    matches
}

fn add_candidate(matches: &mut Vec<PathBuf>, root: &Path, source: &Path) {
    if let Some(file) = checked_file(&root.join(source), Some(root)) {
        if !matches.contains(&file) {
            matches.push(file);
        }
    }
}

fn has_project_marker(root: &Path) -> bool {
    if [
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "go.mod",
        "CMakeLists.txt",
    ]
    .iter()
    .any(|name| root.join(name).is_file())
    {
        return true;
    }
    fs::read_dir(root).is_ok_and(|entries| {
        entries
            .take(MAX_MARKER_ENTRIES)
            .filter_map(Result::ok)
            .any(|entry| {
                let path = entry.path();
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        ["csproj", "vbproj", "fsproj", "vcxproj", "sln", "slnx"]
                            .iter()
                            .any(|marker| ext.eq_ignore_ascii_case(marker))
                    })
                    && entry.file_type().is_ok_and(|kind| kind.is_file())
            })
    })
}

fn source_context(hwnd: isize, app: &str) -> SourceContext {
    let context = || {
        let exe = Path::new(app).file_name()?.to_str()?;
        let is_vs = exe.eq_ignore_ascii_case("devenv.exe");
        let has_path_title = [
            "Code.exe",
            "Code - Insiders.exe",
            "VSCodium.exe",
            "notepad++.exe",
        ]
        .iter()
        .any(|name| exe.eq_ignore_ascii_case(name));
        if !is_vs && !has_path_title {
            return None;
        }
        // Do not read a window that has been closed and whose handle now
        // belongs to a different program.
        if !app_id_for_window(hwnd)?.eq_ignore_ascii_case(app) {
            return None;
        }
        if is_vs {
            use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(hwnd as _, &mut pid) };
            return (pid != 0).then(|| probe_visual_studio(pid));
        }
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW;
        let mut title = [0u16; 4096];
        let len = unsafe { GetWindowTextW(hwnd as _, title.as_mut_ptr(), title.len() as i32) };
        if len <= 0 || len as usize == title.len() - 1 {
            return None;
        }
        let title = String::from_utf16(&title[..len as usize]).ok()?;
        Some(SourceContext {
            document: title_document(exe, &title),
            roots: Vec::new(),
        })
    };
    context().unwrap_or_default()
}

fn title_document(exe: &str, title: &str) -> Option<PathBuf> {
    let path = if exe.eq_ignore_ascii_case("notepad++.exe") {
        title.strip_suffix(" - Notepad++")?
    } else {
        // VS Code's default title contains only the file name. Accept the
        // current document only when the title actually starts with its path.
        title.split(" - ").next()?
    };
    let path = PathBuf::from(path.trim().trim_start_matches(['*', '●']).trim_start());
    local_drive_path(&path).then_some(path)
}

fn probe_visual_studio(pid: u32) -> SourceContext {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let started = std::thread::Builder::new()
        .name("vs-source-context".into())
        .spawn(move || {
            // COM may wait on a busy IDE. Each click has a limited wait and at
            // most one outstanding probe is allowed across all clicks.
            let Ok(_probe) = VS_PROBE.try_lock() else {
                return;
            };
            let _ = tx.send(vs_context(pid));
        });
    if started.is_err() {
        return SourceContext::default();
    }
    rx.recv_timeout(PROBE_WAIT).unwrap_or_default()
}

fn vs_context(pid: u32) -> SourceContext {
    use windows::core::Interface;
    use windows::Win32::System::Com::{
        CoInitializeEx, CoTaskMemFree, CoUninitialize, CreateBindCtx, GetRunningObjectTable,
        IDispatch, IMoniker, COINIT_APARTMENTTHREADED,
    };

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }
    if unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_err() {
        return SourceContext::default();
    }
    let _apartment = Apartment;
    let get_dte = || -> Option<IDispatch> {
        let rot = unsafe { GetRunningObjectTable(0) }.ok()?;
        let bind = unsafe { CreateBindCtx(0) }.ok()?;
        let iter = unsafe { rot.EnumRunning() }.ok()?;
        let key = format!("!VisualStudio.DTE.17.0:{pid}");
        for _ in 0..256 {
            let mut next = [None];
            if unsafe { iter.Next(&mut next, None) }.is_err() {
                return None;
            }
            let moniker = next[0].take()?;
            let Ok(name) = (unsafe { moniker.GetDisplayName(&bind, None::<&IMoniker>) }) else {
                continue;
            };
            let matched = unsafe { name.to_string() }.is_ok_and(|name| name == key);
            unsafe { CoTaskMemFree(Some(name.0.cast())) };
            if matched {
                return unsafe { rot.GetObject(&moniker) }.ok()?.cast().ok();
            }
        }
        None
    };
    let Some(dte) = get_dte() else {
        return SourceContext::default();
    };
    let document = DispatchValue::get(&dte, windows::core::w!("ActiveDocument"));
    let document = document.as_ref().and_then(DispatchValue::dispatch);
    let document_path = document.and_then(|doc| dispatch_path(doc, windows::core::w!("FullName")));
    let project = document
        .and_then(|doc| DispatchValue::get(doc, windows::core::w!("ProjectItem")))
        .and_then(|item| {
            DispatchValue::get(item.dispatch()?, windows::core::w!("ContainingProject"))
        })
        .and_then(|project| dispatch_path(project.dispatch()?, windows::core::w!("FullName")));
    let solution = DispatchValue::get(&dte, windows::core::w!("Solution"))
        .and_then(|sln| dispatch_path(sln.dispatch()?, windows::core::w!("FullName")));
    let roots = [project, solution]
        .into_iter()
        .flatten()
        .filter(|path| local_drive_path(path))
        .filter_map(|path| path.parent().map(Path::to_path_buf))
        .collect();
    SourceContext {
        document: document_path,
        roots,
    }
}

struct DispatchValue(windows::Win32::System::Variant::VARIANT);

impl DispatchValue {
    fn get(
        object: &windows::Win32::System::Com::IDispatch,
        name: windows::core::PCWSTR,
    ) -> Option<Self> {
        use windows::Win32::System::Com::{DISPATCH_PROPERTYGET, DISPPARAMS};
        let iid = windows::core::GUID::zeroed();
        let mut member = 0;
        let mut output = Self(Default::default());
        unsafe {
            object.GetIDsOfNames(&iid, &name, 1, 0, &mut member).ok()?;
            object
                .Invoke(
                    member,
                    &iid,
                    0,
                    DISPATCH_PROPERTYGET,
                    &DISPPARAMS::default(),
                    Some(&mut output.0),
                    None,
                    None,
                )
                .ok()?;
        }
        Some(output)
    }

    fn dispatch(&self) -> Option<&windows::Win32::System::Com::IDispatch> {
        use windows::Win32::System::Variant::VT_DISPATCH;
        // The borrowed interface is valid until VariantClear in Drop.
        unsafe {
            let value = &*self.0.Anonymous.Anonymous;
            if value.vt == VT_DISPATCH {
                value.Anonymous.pdispVal.as_ref()
            } else {
                None
            }
        }
    }
}

impl Drop for DispatchValue {
    fn drop(&mut self) {
        let _ = unsafe { windows::Win32::System::Variant::VariantClear(&mut self.0) };
    }
}

fn dispatch_path(
    object: &windows::Win32::System::Com::IDispatch,
    name: windows::core::PCWSTR,
) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Variant::VT_BSTR;
    let value = DispatchValue::get(object, name)?;
    let raw = unsafe { &*value.0.Anonymous.Anonymous };
    if raw.vt != VT_BSTR {
        return None;
    }
    let path = unsafe { &*raw.Anonymous.bstrVal };
    (!path.is_empty()).then(|| PathBuf::from(std::ffi::OsString::from_wide(path)))
}

fn file_matches(name: &std::ffi::OsStr, wanted: &std::ffi::OsStr) -> bool {
    name.eq_ignore_ascii_case(wanted)
}

fn checked_file(path: &Path, root: Option<&Path>) -> Option<PathBuf> {
    let canonical = fs::canonicalize(path).ok()?;
    (canonical.is_file() && root.is_none_or(|root| canonical.starts_with(root)))
        .then_some(canonical)
}

fn resolve(root: &Path, source: &Path) -> Result<Vec<PathBuf>, &'static str> {
    if source.components().count() != 1
        || source.as_os_str().to_string_lossy().contains(['/', '\\'])
    {
        return Ok(checked_file(&root.join(source), Some(root))
            .into_iter()
            .collect());
    }
    let mut stack = vec![root.to_path_buf()];
    let mut candidates = Vec::new();
    let mut visited = 0;
    let deadline = Instant::now() + Duration::from_secs(2);
    let incomplete = "未能完整搜索项目。请选中带目录的路径，例如 src/main.rs:42。";
    while let Some(folder) = stack.pop() {
        if Instant::now() >= deadline {
            return Err(incomplete);
        }
        for entry in fs::read_dir(folder).map_err(|_| incomplete)? {
            visited += 1;
            if visited > 50_000 || Instant::now() >= deadline {
                return Err(incomplete);
            }
            let entry = entry.map_err(|_| incomplete)?;
            let kind = entry.file_type().map_err(|_| incomplete)?;
            let name = entry.file_name();
            if kind.is_dir() {
                use std::os::windows::fs::MetadataExt;
                if ![".git", "target", "node_modules", "dist"]
                    .iter()
                    .any(|s| name.eq_ignore_ascii_case(s))
                    && entry.metadata().map_err(|_| incomplete)?.file_attributes() & 0x400 == 0
                {
                    stack.push(entry.path());
                }
            } else if kind.is_file() && file_matches(&name, source.as_os_str()) {
                if let Some(path) = checked_file(&entry.path(), Some(root)) {
                    candidates.push(path);
                }
                if candidates.len() > 20 {
                    return Err("匹配到太多同名文件。请选中带目录的路径。");
                }
            }
        }
    }
    candidates.sort();
    candidates.dedup();
    Ok(candidates)
}

fn choose_candidate(root: Option<&Path>, candidates: &[PathBuf]) -> Option<PathBuf> {
    // Each candidate must be explicitly accepted; cancellation never opens a file.
    let total = candidates.len();
    for (index, path) in candidates.iter().enumerate() {
        let display = root
            .and_then(|root| path.strip_prefix(root).ok())
            .unwrap_or(path);
        let msg = format!(
            "找到 {total} 个匹配文件（第 {} 个）：\n{}\n\n「是」打开此文件；「否」查看下一个。",
            index + 1,
            display.display()
        );
        match prompt(&msg, MB_YESNOCANCEL) {
            IDYES => return Some(path.clone()),
            IDCANCEL | 0 => return None,
            _ => {}
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditorKind {
    VsCode,
    VisualStudio,
    NotepadPlusPlus,
    SublimeText,
}

impl EditorKind {
    pub(crate) fn from_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        match name.to_ascii_lowercase().as_str() {
            "code.exe" | "code - insiders.exe" | "vscodium.exe" => Some(Self::VsCode),
            "devenv.exe" => Some(Self::VisualStudio),
            "notepad++.exe" => Some(Self::NotepadPlusPlus),
            "subl.exe" | "sublime_text.exe" => Some(Self::SublimeText),
            _ => None,
        }
    }

    fn arguments(
        self,
        file: &Path,
        location: &Location<'_>,
    ) -> Result<Vec<OsString>, &'static str> {
        if self == Self::VsCode {
            return Ok(vec!["--goto".into(), goto_target(file, location)?.into()]);
        }
        if self == Self::SublimeText {
            return Ok(vec![goto_target(file, location)?.into()]);
        }
        let path = editor_file_path(file)?;
        if self == Self::VisualStudio {
            return Ok(vec![
                "/Edit".into(),
                path.into(),
                "/Command".into(),
                format!("Edit.GoTo {}", location.line).into(),
            ]);
        }
        let mut args = vec![format!("-n{}", location.line).into()];
        if let Some(column) = location.column {
            args.push(format!("-c{column}").into());
        }
        args.push(path.into());
        Ok(args)
    }
}

fn editor_at(path: &Path) -> Option<(EditorKind, PathBuf)> {
    let kind = EditorKind::from_path(path)?;
    (local_drive_path(path) && path.is_file()).then(|| (kind, path.to_owned()))
}

fn find_editor(
    config: &ConfigFile,
    origin: Option<&(isize, String)>,
) -> Result<(EditorKind, PathBuf), JumpError> {
    if !config.settings.automatically_select_editor() {
        let configured = config.settings.editor_code_path.trim();
        if configured.is_empty() {
            return Err(JumpError::MissingConfig(
                "请在扩展设置中选择目标编辑器，或开启自动选择。",
            ));
        }
        return editor_at(Path::new(configured)).ok_or(JumpError::MissingConfig(
            "设置中的编辑器路径无效，请重新选择受支持的编辑器。",
        ));
    }
    if let Some((hwnd, app)) = origin {
        let mut path = PathBuf::from(app);
        if EditorKind::from_path(&path).is_some()
            && app_id_for_window(*hwnd).is_some_and(|actual| actual.eq_ignore_ascii_case(app))
        {
            if path
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("sublime_text.exe"))
            {
                let helper = path.with_file_name("subl.exe");
                if helper.is_file() {
                    path = helper;
                }
            }
            if let Some(editor) = editor_at(&path) {
                return Ok(editor);
            }
        }
    }
    const USER_PATHS: &[&str] = &[
        "Programs/Microsoft VS Code/Code.exe",
        "Programs/Microsoft VS Code Insiders/Code - Insiders.exe",
        "Programs/VSCodium/VSCodium.exe",
    ];
    const SYSTEM_PATHS: &[&str] = &[
        "Microsoft VS Code/Code.exe",
        "Microsoft VS Code Insiders/Code - Insiders.exe",
        "VSCodium/VSCodium.exe",
        "Notepad++/notepad++.exe",
        "Sublime Text/subl.exe",
        "Sublime Text 3/subl.exe",
        "Microsoft Visual Studio/2022/Community/Common7/IDE/devenv.exe",
        "Microsoft Visual Studio/2022/Professional/Common7/IDE/devenv.exe",
        "Microsoft Visual Studio/2022/Enterprise/Common7/IDE/devenv.exe",
    ];
    [
        ("LOCALAPPDATA", USER_PATHS),
        ("ProgramFiles", SYSTEM_PATHS),
        ("ProgramFiles(x86)", SYSTEM_PATHS),
    ]
    .into_iter()
    .filter_map(|(key, paths)| Some((PathBuf::from(std::env::var_os(key)?), paths)))
    .find_map(|(root, paths)| paths.iter().find_map(|path| editor_at(&root.join(path))))
    .ok_or(JumpError::MissingConfig(
        "未探测到受支持的编辑器，请在常规设置中选择编辑器程序。",
    ))
}

fn editor_file_path(file: &Path) -> Result<&str, &'static str> {
    if !local_drive_path(file) {
        return Err("跳转仅支持本地盘符路径。");
    }
    let path = file.to_str().ok_or("源文件路径无法传给编辑器。")?;
    Ok(path.strip_prefix(r"\\?\").unwrap_or(path))
}

fn goto_target(file: &Path, location: &Location<'_>) -> Result<String, &'static str> {
    let path = editor_file_path(file)?;
    let mut target = format!("{path}:{}", location.line);
    if let Some(column) = location.column {
        target.push_str(&format!(":{column}"));
    }
    Ok(target)
}

fn launch(
    kind: EditorKind,
    editor: &Path,
    file: &Path,
    location: &Location<'_>,
) -> Result<(), &'static str> {
    Command::new(editor)
        .args(kind.arguments(file, location)?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|_| "无法启动所选编辑器，请检查安装位置。")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn location(line: u32, column: Option<u32>) -> Location<'static> {
        Location {
            path: "main.rs",
            line,
            column,
        }
    }

    #[test]
    fn builds_editor_arguments_for_paths_with_spaces_and_optional_column() {
        let file = Path::new(r"\\?\D:\我的 项目\Program.cs");
        let path = r"D:\我的 项目\Program.cs";
        assert_eq!(
            EditorKind::NotepadPlusPlus
                .arguments(file, &location(10, Some(27)))
                .unwrap(),
            ["-n10", "-c27", path].map(OsString::from),
        );
        assert_eq!(
            EditorKind::NotepadPlusPlus
                .arguments(file, &location(10, None))
                .unwrap(),
            ["-n10", path].map(OsString::from),
        );
        assert_eq!(
            EditorKind::SublimeText
                .arguments(file, &location(10, Some(27)))
                .unwrap(),
            [format!("{path}:10:27")].map(OsString::from),
        );
        assert_eq!(
            EditorKind::VisualStudio
                .arguments(file, &location(10, Some(27)))
                .unwrap(),
            ["/Edit", path, "/Command", "Edit.GoTo 10"].map(OsString::from),
        );
    }

    #[test]
    fn identifies_supported_executables_without_accepting_other_programs() {
        assert_eq!(
            EditorKind::from_path(Path::new("NOTEPAD++.EXE")),
            Some(EditorKind::NotepadPlusPlus)
        );
        assert_eq!(
            EditorKind::from_path(Path::new("devenv.exe")),
            Some(EditorKind::VisualStudio)
        );
        assert_eq!(
            EditorKind::from_path(Path::new("Code.exe")),
            Some(EditorKind::VsCode)
        );
        assert_eq!(
            EditorKind::from_path(Path::new("subl.exe")),
            Some(EditorKind::SublimeText)
        );
        assert_eq!(EditorKind::from_path(Path::new("notepad.exe")), None);
        assert_eq!(EditorKind::from_path(Path::new("notepad++.exe.cmd")), None);
    }

    #[test]
    fn goto_target_appends_line_and_optional_column() {
        let line_only = Location {
            path: "main.rs",
            line: 42,
            column: None,
        };
        assert_eq!(
            goto_target(Path::new("C:\\proj\\src\\main.rs"), &line_only).unwrap(),
            "C:\\proj\\src\\main.rs:42"
        );
        let with_column = Location {
            path: "main.rs",
            line: 42,
            column: Some(7),
        };
        assert_eq!(
            goto_target(Path::new("C:\\proj\\my folder\\main.rs"), &with_column).unwrap(),
            "C:\\proj\\my folder\\main.rs:42:7"
        );
    }

    #[test]
    fn goto_target_strips_verbatim_prefix_and_rejects_non_drive_paths() {
        let loc = location(3, None);
        assert_eq!(
            goto_target(Path::new(r"\\?\C:\proj\main.rs"), &loc).unwrap(),
            r"C:\proj\main.rs:3"
        );
        assert!(goto_target(Path::new(r"\\server\share\main.rs"), &loc).is_err());
        assert!(goto_target(Path::new(r"\\?\Volume{abc}\main.rs"), &loc).is_err());
    }

    #[test]
    fn resolve_only_accepts_files_inside_the_project_root() {
        let base = temp_dir("resolve");
        let root = base.join("project");
        let src = root.join("src");
        let outside = base.join("outside");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(src.join("main.rs"), "fn main() {}").unwrap();
        fs::write(src.join("main.rs.bak"), "x").unwrap();
        fs::write(outside.join("main.rs"), "secret").unwrap();
        let root = fs::canonicalize(&root).unwrap();

        // Directory-qualified path resolves only under the project root.
        let found = resolve(&root, Path::new("src/main.rs")).unwrap();
        assert_eq!(found, vec![fs::canonicalize(src.join("main.rs")).unwrap()]);
        // Traversal outside the root is refused at parse time.
        assert!(location::parse("../outside/main.rs:1").is_none());
        assert!(resolve(&root, Path::new("../outside/main.rs"))
            .unwrap()
            .is_empty());
        assert!(resolve(&root, Path::new("C:/other/main.rs"))
            .unwrap()
            .is_empty());
        // Bare file name searches recursively and ignores non-matching names.
        let found = resolve(&root, Path::new("main.rs")).unwrap();
        assert_eq!(found, vec![fs::canonicalize(src.join("main.rs")).unwrap()]);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_reports_multiple_ambiguous_bare_files() {
        let base = temp_dir("ambiguous");
        let root = base.join("project");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::write(root.join("a").join("main.rs"), "a").unwrap();
        fs::write(root.join("b").join("main.rs"), "b").unwrap();
        let root = fs::canonicalize(&root).unwrap();
        let found = resolve(&root, Path::new("main.rs")).unwrap();
        assert_eq!(found.len(), 2);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn bare_file_name_search_is_case_insensitive() {
        let base = temp_dir("case-insensitive");
        let root = base.join("proj");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src").join("Main.RS"), "fn main() {}").unwrap();
        let root = fs::canonicalize(&root).unwrap();
        let found = resolve(&root, Path::new("main.rs")).unwrap();
        assert_eq!(
            found,
            vec![fs::canonicalize(root.join("src").join("Main.RS")).unwrap()]
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_skips_ignored_directories() {
        let base = temp_dir("ignored");
        let root = base.join("project");
        for dir in ["target", "node_modules", ".git", "dist", "src"] {
            fs::create_dir_all(root.join(dir)).unwrap();
            fs::write(root.join(dir).join("main.rs"), dir).unwrap();
        }
        let root = fs::canonicalize(&root).unwrap();
        let found = resolve(&root, Path::new("main.rs")).unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with(Path::new("src").join("main.rs")));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn automatic_resolution_prefers_declared_roots_and_keeps_ambiguity() {
        let base = temp_dir("declared-roots");
        let root = base.join("solution");
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        let primary = project.join("Program.cs");
        let secondary = root.join("Program.cs");
        let unrelated = base.join("Program.cs");
        for file in [&primary, &secondary, &unrelated] {
            fs::write(file, "target").unwrap();
        }
        fs::write(base.join("Cargo.toml"), "").unwrap();
        let primary = fs::canonicalize(primary).unwrap();
        let secondary = fs::canonicalize(secondary).unwrap();
        let context = SourceContext {
            document: Some(unrelated),
            roots: vec![project.clone(), project, root],
        };
        assert_eq!(
            automatic_candidates(&context, Path::new("Program.cs")),
            vec![primary, secondary]
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn automatic_resolution_uses_ancestor_markers_without_scanning_subdirectories() {
        let base = temp_dir("project-markers");
        let src = base.join("src");
        let logs = base.join("logs").join("build");
        fs::create_dir_all(&logs).unwrap();
        fs::create_dir_all(&src).unwrap();
        fs::write(base.join("Example.csproj"), "").unwrap();
        let document = logs.join("errors.txt");
        let target = src.join("Program.cs");
        fs::write(&document, "diagnostic").unwrap();
        fs::write(&target, "target").unwrap();
        let context = SourceContext {
            document: Some(document),
            roots: Vec::new(),
        };
        assert_eq!(
            automatic_candidates(&context, Path::new("src/Program.cs")),
            vec![fs::canonicalize(target).unwrap()]
        );
        assert!(automatic_candidates(&context, Path::new("Program.cs")).is_empty());
        assert!(matches!(
            choose_project_file(
                Path::new("Program.cs"),
                &rustytext_core::config::default_config()
            ),
            Err(JumpError::MissingConfig(_))
        ));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn source_title_requires_a_complete_local_document_path() {
        assert_eq!(
            title_document("Notepad++.exe", r"*D:\A - B\错误.txt - Notepad++"),
            Some(PathBuf::from(r"D:\A - B\错误.txt"))
        );
        assert_eq!(
            title_document("Code.exe", r"D:\Demo\error.log - Demo - Visual Studio Code"),
            Some(PathBuf::from(r"D:\Demo\error.log"))
        );
        assert!(title_document("Code.exe", "Program.cs - Demo - Visual Studio Code").is_none());
        assert!(
            title_document("Code.exe", r"\\server\share\error.log - Visual Studio Code").is_none()
        );
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "rustytext-editor-jump-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }
}
