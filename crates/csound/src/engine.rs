use libloading::Library;
use std::ffi::{CStr, CString, OsStr, OsString, c_char, c_int, c_void};
use std::sync::{Arc, OnceLock};

type Handle = *mut c_void;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetPlatform {
    Linux,
    MacOs,
    Windows,
}

impl TargetPlatform {
    const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Candidate {
    /// Explicit host override (`RUSTEL_CSOUND_LIBRARY`), a bare Unix SONAME,
    /// or an absolute Unix framework/library path.
    Direct(OsString),
    /// Windows bare DLL name loaded with `LOAD_LIBRARY_SEARCH_APPLICATION_DIR
    /// | LOAD_LIBRARY_SEARCH_SYSTEM32` so the current directory is never searched.
    #[cfg_attr(not(windows), allow(dead_code))]
    WindowsSystem(OsString),
    /// Windows absolute DLL path loaded with `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR
    /// | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS` so sibling DLLs resolve without
    /// falling back to the current working directory.
    #[cfg_attr(not(windows), allow(dead_code))]
    WindowsAbsolute(OsString),
}

impl Candidate {
    fn path(&self) -> &OsStr {
        match self {
            Self::Direct(path) | Self::WindowsSystem(path) | Self::WindowsAbsolute(path) => path,
        }
    }
}

fn is_posix_absolute(path: &OsStr) -> bool {
    path.as_encoded_bytes().starts_with(b"/")
}

fn is_windows_absolute(path: &OsStr) -> bool {
    let bytes = path.as_encoded_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/'))
        || bytes.starts_with(b"\\\\")
}

fn split_windows_path(path_env: &OsStr) -> Vec<std::path::PathBuf> {
    #[cfg(windows)]
    {
        std::env::split_paths(path_env).collect()
    }
    #[cfg(not(windows))]
    {
        path_env
            .to_string_lossy()
            .split(';')
            .map(|entry| entry.trim_matches('"'))
            .filter(|entry| !entry.is_empty())
            .map(std::path::PathBuf::from)
            .collect()
    }
}

/// Where the host's Csound library is looked for, in order: the environment
/// override, then trusted system/install locations for the current OS.
/// Never emits a relative path with a separator or searches the current
/// working directory.
fn library_candidates(
    platform: TargetPlatform,
    override_path: Option<OsString>,
    home: Option<OsString>,
    program_files: Option<OsString>,
    path_env: Option<OsString>,
) -> Vec<Candidate> {
    // An empty override, as a shell wrapper or an `.env` file leaves it,
    // names no library: the usual places are searched.
    if let Some(path) = override_path.filter(|path| !path.is_empty()) {
        return vec![Candidate::Direct(path)];
    }
    match platform {
        TargetPlatform::Linux => vec![
            Candidate::Direct("libcsound64.so.6.0".into()),
            Candidate::Direct("libcsound64.so".into()),
        ],
        TargetPlatform::MacOs => {
            let mut candidates = vec![Candidate::Direct(
                "/Library/Frameworks/CsoundLib64.framework/CsoundLib64".into(),
            )];
            if let Some(home) = home
                && is_posix_absolute(&home)
            {
                candidates.push(Candidate::Direct(
                    std::path::PathBuf::from(home)
                        .join("Library/Frameworks/CsoundLib64.framework/CsoundLib64")
                        .into(),
                ));
            }
            candidates.push(Candidate::Direct(
                "/opt/homebrew/lib/libcsound64.dylib".into(),
            ));
            candidates.push(Candidate::Direct("/usr/local/lib/libcsound64.dylib".into()));
            candidates.push(Candidate::Direct("/opt/local/lib/libcsound64.dylib".into()));
            candidates
        }
        TargetPlatform::Windows => {
            let mut candidates = Vec::new();
            if let Some(program_files) = program_files
                && is_windows_absolute(&program_files)
            {
                let bin = std::path::PathBuf::from(program_files)
                    .join("Csound6_x64")
                    .join("bin");
                candidates.push(Candidate::WindowsAbsolute(bin.join("csound64.dll").into()));
                candidates.push(Candidate::WindowsAbsolute(
                    bin.join("libcsound64.dll").into(),
                ));
            }
            if let Some(path_env) = path_env {
                for dir in split_windows_path(&path_env) {
                    if is_windows_absolute(dir.as_os_str()) {
                        candidates
                            .push(Candidate::WindowsAbsolute(dir.join("csound64.dll").into()));
                        candidates.push(Candidate::WindowsAbsolute(
                            dir.join("libcsound64.dll").into(),
                        ));
                    }
                }
            }
            candidates.push(Candidate::WindowsSystem("csound64.dll".into()));
            candidates.push(Candidate::WindowsSystem("libcsound64.dll".into()));
            candidates
        }
    }
}

unsafe fn open_candidate(candidate: &Candidate) -> Option<Library> {
    match candidate {
        Candidate::Direct(path) => unsafe { Library::new(path) }.ok(),
        #[cfg(windows)]
        Candidate::WindowsSystem(name) => {
            // LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32
            const FLAGS: u32 = 0x0000_0200 | 0x0000_0800;
            unsafe {
                libloading::os::windows::Library::load_with_flags(name, FLAGS)
                    .map(Library::from)
                    .ok()
            }
        }
        #[cfg(windows)]
        Candidate::WindowsAbsolute(path) => {
            if !std::path::Path::new(path).is_file() {
                return None;
            }
            // LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS
            const FLAGS: u32 = 0x0000_0100 | 0x0000_1000;
            unsafe {
                libloading::os::windows::Library::load_with_flags(path, FLAGS)
                    .map(Library::from)
                    .ok()
            }
        }
        #[cfg(not(windows))]
        Candidate::WindowsSystem(path) | Candidate::WindowsAbsolute(path) => {
            unsafe { Library::new(path) }.ok()
        }
    }
}

/// The plugin folder of the framework a library path sits inside. Csound
/// keeps its built install path, so a framework copied elsewhere, such as
/// under the home directory, leaves its plugins behind without it.
fn opcode_dir(library: &OsStr) -> Option<std::path::PathBuf> {
    let mut directory = std::path::Path::new(library).parent()?;
    while !directory.as_os_str().is_empty() {
        if directory
            .extension()
            .is_some_and(|extension| extension == "framework")
        {
            let plugins = directory.join("Resources").join("Opcodes64");
            return plugins.is_dir().then_some(plugins);
        }
        directory = directory.parent()?;
    }
    None
}

struct Api {
    _library: Library,
    create: unsafe extern "C" fn(Handle) -> Handle,
    destroy: unsafe extern "C" fn(Handle),
    cleanup: unsafe extern "C" fn(Handle) -> c_int,
    option: unsafe extern "C" fn(Handle, *const c_char) -> c_int,
    host_audio: unsafe extern "C" fn(Handle, c_int, c_int),
    compile: unsafe extern "C" fn(Handle, *const c_char) -> c_int,
    start: unsafe extern "C" fn(Handle) -> c_int,
    perform: unsafe extern "C" fn(Handle) -> c_int,
    spout: unsafe extern "C" fn(Handle) -> *mut f64,
    ksmps: unsafe extern "C" fn(Handle) -> u32,
    channels: unsafe extern "C" fn(Handle) -> u32,
    sample_rate: unsafe extern "C" fn(Handle) -> f64,
    full_scale: unsafe extern "C" fn(Handle) -> f64,
    input: unsafe extern "C" fn(Handle, *const c_char),
    buffer: unsafe extern "C" fn(Handle, c_int),
    message: unsafe extern "C" fn(Handle) -> *const c_char,
    message_attr: unsafe extern "C" fn(Handle) -> c_int,
    pop: unsafe extern "C" fn(Handle),
    destroy_buffer: unsafe extern "C" fn(Handle),
}

impl Api {
    fn load() -> Result<Arc<Self>, String> {
        static API: OnceLock<Result<Arc<Api>, String>> = OnceLock::new();
        API.get_or_init(Self::open).clone()
    }

    fn open() -> Result<Arc<Self>, String> {
        // The library and its dependencies execute native code. Only the host
        // environment, never a score, supplies its search path.
        let (path, library) = library_candidates(
            TargetPlatform::current(),
            std::env::var_os("RUSTEL_CSOUND_LIBRARY"),
            std::env::var_os("HOME"),
            std::env::var_os("ProgramFiles"),
            std::env::var_os("PATH"),
        )
        .iter()
        .find_map(|candidate| {
            unsafe { open_candidate(candidate) }
                .map(|library| (candidate.path().to_os_string(), library))
        })
        .ok_or("Csound 6 is not available. Install double-precision Csound 6.18 or set RUSTEL_CSOUND_LIBRARY to its shared library")?;
        // All symbols below use the Csound 6 public C ABI. Check its version and
        // MYFLT width before passing a handle or reading sample memory.
        unsafe {
            let version: unsafe extern "C" fn() -> c_int = *library
                .get(b"csoundGetVersion\0")
                .map_err(|_| "Csound has no version API")?;
            let size: unsafe extern "C" fn() -> c_int = *library
                .get(b"csoundGetSizeOfMYFLT\0")
                .map_err(|_| "Csound has no sample format API")?;
            if !(6_180..7_000).contains(&version()) || size() != 8 {
                return Err("Csound needs version 6.18 or later in the 6.x series, with double-precision samples".into());
            }
            macro_rules! symbol {
                ($name:literal) => {
                    *library
                        .get(concat!($name, "\0").as_bytes())
                        .map_err(|_| concat!("Csound is missing ", $name))?
                };
            }
            let initialize: unsafe extern "C" fn(c_int) -> c_int = symbol!("csoundInitialize");
            if initialize(3) < 0 {
                return Err("Csound could not initialize".into());
            }
            if let Some(directory) = opcode_dir(&path)
                && std::env::var_os("OPCODE6DIR64").is_none()
            {
                let directory = CString::new(directory.as_os_str().as_encoded_bytes())
                    .map_err(|_| "Csound opcode directory contains a zero byte")?;
                let set_env: unsafe extern "C" fn(*const c_char, *const c_char) -> c_int =
                    symbol!("csoundSetGlobalEnv");
                // OnceLock sets this Csound default before any engine exists.
                // Csound copies the value without changing the process environment.
                if set_env(c"OPCODE6DIR64".as_ptr(), directory.as_ptr()) != 0 {
                    return Err("Csound could not set its opcode directory".into());
                }
            }
            Ok(Arc::new(Self {
                create: symbol!("csoundCreate"),
                destroy: symbol!("csoundDestroy"),
                cleanup: symbol!("csoundCleanup"),
                option: symbol!("csoundSetOption"),
                host_audio: symbol!("csoundSetHostImplementedAudioIO"),
                compile: symbol!("csoundCompileOrc"),
                start: symbol!("csoundStart"),
                perform: symbol!("csoundPerformKsmps"),
                spout: symbol!("csoundGetSpout"),
                ksmps: symbol!("csoundGetKsmps"),
                channels: symbol!("csoundGetNchnls"),
                sample_rate: symbol!("csoundGetSr"),
                input: symbol!("csoundInputMessage"),
                full_scale: symbol!("csoundGet0dBFS"),
                buffer: symbol!("csoundCreateMessageBuffer"),
                message: symbol!("csoundGetFirstMessage"),
                message_attr: symbol!("csoundGetFirstMessageAttr"),
                pop: symbol!("csoundPopFirstMessage"),
                destroy_buffer: symbol!("csoundDestroyMessageBuffer"),
                _library: library,
            }))
        }
    }
}

/// The handle stays on the thread which creates and performs it.
pub(super) struct Engine {
    api: Arc<Api>,
    handle: Handle,
}

impl Engine {
    pub(super) fn new(sources: &[String], sample_rate: u32) -> Result<Self, String> {
        if !(8_000..=384_000).contains(&sample_rate) {
            return Err("Csound sample rate must be between 8000 and 384000 Hz".into());
        }
        let api = Api::load()?;
        // Csound owns the handle and its message buffer until Drop.
        let handle = unsafe { (api.create)(std::ptr::null_mut()) };
        if handle.is_null() {
            return Err("Csound could not create an engine".into());
        }
        let mut engine = Self { api, handle };
        unsafe {
            (engine.api.buffer)(handle, 0);
            (engine.api.host_audio)(handle, 1, 0);
        }
        for option in [
            "-n".to_string(),
            "-d".into(),
            "-m0".into(),
            "--sample-accurate".into(),
            "--ksmps=1".into(),
            "--nchnls=2".into(),
            "--0dbfs=1".into(),
            format!("--sample-rate={sample_rate}"),
        ] {
            let option = CString::new(option).expect("the option text has no interior zero byte");
            if unsafe { (engine.api.option)(handle, option.as_ptr()) } != 0 {
                return Err(engine.error("Csound refused an audio option"));
            }
        }
        engine.compile(&format!(
            "sr={sample_rate}\nksmps=1\nnchnls=2\n0dbfs=1\n{}",
            include_str!("presets.orc")
        ))?;
        if unsafe { (engine.api.start)(handle) } != 0 {
            return Err(engine.error("Csound could not start"));
        }
        // Csound marks its startup banner as an error message too.
        engine.messages();
        // Starting first initializes preset tables before later orchestra revisions.
        for source in sources {
            engine.compile(source)?;
        }
        // These bounds justify the two sample reads in frame().
        unsafe {
            if (engine.api.ksmps)(handle) != 1
                || (engine.api.channels)(handle) != 2
                || (engine.api.sample_rate)(handle) != f64::from(sample_rate)
                || (engine.api.full_scale)(handle) != 1.0
                || (engine.api.spout)(handle).is_null()
            {
                return Err("Csound orchestra must use the host sample rate, two output channels, ksmps=1 and 0dbfs=1".into());
            }
        }
        engine.check_messages()?;
        Ok(engine)
    }

    fn compile(&mut self, source: &str) -> Result<(), String> {
        let source = CString::new(source).map_err(|_| "Csound orchestra contains a NUL byte")?;
        if unsafe { (self.api.compile)(self.handle, source.as_ptr()) } != 0 {
            return Err(self.error("Csound orchestra did not compile"));
        }
        Ok(())
    }

    pub(super) fn score(&mut self, score: &str) -> Result<(), String> {
        let score = CString::new(score).map_err(|_| "Csound score contains a NUL byte")?;
        // inputMessage consumes the string synchronously.
        unsafe { (self.api.input)(self.handle, score.as_ptr()) };
        self.check_messages()
    }

    pub(super) fn frame(&mut self) -> Result<[f32; 2], String> {
        // The engine owns a stereo, one-frame spout for its whole lifetime.
        unsafe {
            if (self.api.perform)(self.handle) != 0 {
                return Err(self.error("Csound performance stopped"));
            }
            let output = (self.api.spout)(self.handle);
            let frame = [*output as f32, *output.add(1) as f32];
            if frame.iter().any(|v| !v.is_finite()) {
                return Err("Csound produced a non-finite audio sample".into());
            }
            Ok(frame)
        }
    }

    fn messages(&mut self) -> (String, bool) {
        let mut messages = String::new();
        let mut failed = false;
        unsafe {
            loop {
                let message = (self.api.message)(self.handle);
                if message.is_null() {
                    break;
                }
                failed |= (self.api.message_attr)(self.handle) & 0x7000 == 0x1000;
                if messages.len() < 8192 {
                    let message = CStr::from_ptr(message).to_string_lossy();
                    let mut end = message.len().min(8192 - messages.len());
                    while !message.is_char_boundary(end) {
                        end -= 1;
                    }
                    messages.push_str(&message[..end]);
                }
                (self.api.pop)(self.handle);
            }
        }
        (messages, failed)
    }

    pub(super) fn check_messages(&mut self) -> Result<(), String> {
        let (messages, failed) = self.messages();
        if failed {
            Err(format!("Csound performance failed: {}", messages.trim()))
        } else {
            Ok(())
        }
    }

    fn error(&mut self, prefix: &str) -> String {
        format!("{prefix}: {}", self.messages().0.trim())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // No other thread can reach this handle.
        unsafe {
            (self.api.cleanup)(self.handle);
            (self.api.destroy_buffer)(self.handle);
            (self.api.destroy)(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_environment_override_searches_the_usual_places() {
        let platform = TargetPlatform::current();
        assert_eq!(
            library_candidates(platform, Some("".into()), None, None, None),
            library_candidates(platform, None, None, None, None)
        );
    }

    #[test]
    fn the_environment_override_is_the_only_path_looked_at() {
        let candidates = library_candidates(
            TargetPlatform::current(),
            Some("/somewhere/libcsound.dylib".into()),
            None,
            None,
            None,
        );
        assert_eq!(
            candidates,
            [Candidate::Direct("/somewhere/libcsound.dylib".into())]
        );
    }

    #[test]
    fn a_home_supplies_a_user_level_framework_after_the_system_one() {
        let home = "/test-home";
        let with_home =
            library_candidates(TargetPlatform::MacOs, None, Some(home.into()), None, None);
        let without_home = library_candidates(TargetPlatform::MacOs, None, None, None, None);
        assert_eq!(with_home.len(), without_home.len() + 1);
        let at = with_home
            .iter()
            .position(|candidate| {
                candidate.path() == "/Library/Frameworks/CsoundLib64.framework/CsoundLib64"
            })
            .expect("the system framework");
        assert_eq!(
            std::path::Path::new(with_home[at + 1].path()),
            std::path::PathBuf::from(home)
                .join("Library/Frameworks/CsoundLib64.framework/CsoundLib64")
        );
        assert!(
            without_home
                .iter()
                .all(|candidate| !candidate.path().to_string_lossy().contains("test-home"))
        );
        let relative_home = library_candidates(
            TargetPlatform::MacOs,
            None,
            Some("relative/home".into()),
            None,
            None,
        );
        assert_eq!(relative_home, without_home);
    }

    #[test]
    fn default_candidates_never_search_the_current_working_directory() {
        for candidate in library_candidates(TargetPlatform::Linux, None, None, None, None) {
            let text = candidate.path().to_string_lossy();
            assert!(
                !text.contains('/') && !text.contains('\\'),
                "Linux candidate must be a bare SONAME: {text}"
            );
        }
        let macos = library_candidates(
            TargetPlatform::MacOs,
            None,
            Some("/Users/tester".into()),
            None,
            None,
        );
        for candidate in &macos {
            assert!(
                is_posix_absolute(candidate.path()),
                "macOS candidate must be absolute: {:?}",
                candidate.path()
            );
        }
        assert!(macos.contains(&Candidate::Direct(
            "/opt/local/lib/libcsound64.dylib".into()
        )));
        let win_path = OsString::from(r"relative_dir;.;C:\Tools\Csound");
        let win = library_candidates(
            TargetPlatform::Windows,
            None,
            None,
            Some(r"C:\Program Files".into()),
            Some(win_path),
        );
        for candidate in &win {
            match candidate {
                Candidate::Direct(path) => panic!("unexpected direct Windows candidate: {path:?}"),
                Candidate::WindowsAbsolute(path) => {
                    assert!(is_windows_absolute(path), "must be absolute: {path:?}");
                }
                Candidate::WindowsSystem(name) => {
                    let text = name.to_string_lossy();
                    assert!(!text.contains('/') && !text.contains('\\'), "{text}");
                }
            }
        }
        assert!(
            win.iter().any(|candidate| candidate
                .path()
                .to_string_lossy()
                .contains(r"C:\Tools\Csound")),
            "absolute Windows PATH entries must remain searchable: {win:?}"
        );
        assert!(
            win.iter()
                .all(|candidate| !candidate.path().to_string_lossy().contains("relative_dir"))
        );
    }

    #[test]
    fn the_plugin_folder_belongs_to_the_framework_the_library_is_in() {
        let root = tempfile::tempdir().expect("framework directory");
        let plugins = root
            .path()
            .join("CsoundLib64.framework")
            .join("Resources")
            .join("Opcodes64");
        std::fs::create_dir_all(&plugins).expect("plugins");
        let library = root
            .path()
            .join("CsoundLib64.framework")
            .join("Versions")
            .join("6.0")
            .join("CsoundLib64");
        assert_eq!(opcode_dir(library.as_os_str()), Some(plugins));
        assert_eq!(
            opcode_dir(OsStr::new("/opt/homebrew/lib/libcsnd6.dylib")),
            None
        );
        assert_eq!(opcode_dir(OsStr::new("libcsound64.dylib")), None);
    }
}
