use crate::{
    config::{load_controllers, load_project},
    modules::{create_work_dir, load_modules, ModuleConfig, Source, BUILD_FILES},
    plan::{parse_args, Options},
    usage_error,
};
use photonyx_diag::{err, log, Context, Error};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::atomic::{AtomicBool, Ordering},
    thread::sleep,
    time::{Duration, SystemTime},
};

const POLL_INTERVAL: Duration = Duration::from_millis(300);
const SETTLE_INTERVAL: Duration = Duration::from_millis(100);

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

// Polling follows symlinks (shared models are often linked into `src`), file events do not
type Snapshot = BTreeMap<PathBuf, (SystemTime, u64)>;

fn snapshot(paths: &[PathBuf]) -> Snapshot {
    let mut result = Snapshot::new();
    for path in paths {
        collect(path, &mut result);
    }

    return result;
}

fn collect(path: &Path, result: &mut Snapshot) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };

    if meta.is_file() {
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        result.insert(path.to_owned(), (modified, meta.len()));
        return;
    }

    let Ok(entries) = fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        // Written by the build itself
        if !entry.file_name().to_string_lossy().contains(".gen.") {
            collect(&entry.path(), result);
        }
    }
}

/// Waits until files stop changing, e.g. during `git checkout`
fn is_changed(paths: &[PathBuf], seen: &Snapshot) -> bool {
    let mut current = snapshot(paths);
    if current == *seen {
        return false;
    }

    loop {
        sleep(SETTLE_INTERVAL);
        let next = snapshot(paths);
        if next == current {
            return true;
        }

        current = next;
    }
}

fn watched_paths(source: &Source) -> Vec<PathBuf> {
    let dir = match source {
        Source::File(file) => return vec![file.clone()],
        Source::Path(dir) => dir,
    };

    let project = dir.join("photonyx.json");
    let mut paths = vec![dir.join("src"), project.clone()];
    paths.extend(BUILD_FILES.iter().map(|name| dir.join(name)));

    if let Ok(dbs) = load_project(&project) {
        paths.extend(dbs.into_iter().map(|db| db.models));
    }

    if let Ok(controllers) = load_controllers(&project) {
        paths.push(dir.join(controllers));
    }

    return paths;
}

struct Unit {
    module: ModuleConfig,
    /// The project's own module, named after its library
    own: bool,
    watched: Vec<PathBuf>,
    seen: Snapshot,
    failed: bool,
    installed: Option<PathBuf>,
}

impl Unit {
    fn new(module: ModuleConfig, own: bool) -> Self {
        return Unit {
            module,
            own,
            watched: Vec::new(),
            seen: Snapshot::new(),
            failed: false,
            installed: None,
        };
    }

    fn module_name(&self, library: &Path) -> Result<String, Error> {
        if !self.own {
            return Ok(self.module.name.clone());
        }

        let stem = library
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| err!("{}: invalid file name", library.display()))?;

        return Ok(stem.strip_prefix("lib").unwrap_or(stem).to_owned());
    }
}

fn load_units(project: &Path, root: &Path) -> Result<Vec<Unit>, Error> {
    let mut units = Vec::new();
    if BUILD_FILES.iter().any(|name| root.join(name).is_file()) {
        let module = ModuleConfig {
            name: root
                .file_name()
                .map_or("project".into(), |name| name.to_string_lossy())
                .into_owned(),
            source: Source::Path(root.to_owned()),
            driver: None,
        };

        units.push(Unit::new(module, true));
    }

    let modules = load_modules(project)?.unwrap_or_default();
    units.extend(modules.into_iter().map(|module| Unit::new(module, false)));

    if units.is_empty() {
        return Err(
            err!("nothing to run: no build.zig, Cargo.toml or `modules`")
                .context(project.display().to_string()),
        );
    }

    return Ok(units);
}

struct Session {
    options: Options,
    root: PathBuf,
    work_dir: PathBuf,
    units: Vec<Unit>,
    config_seen: Snapshot,
    project_seen: Snapshot,
    server: Option<Child>,
    need_restart: bool,
}

impl Session {
    fn new(options: Options) -> Result<Self, Error> {
        let parent = match options.project.parent() {
            Some(parent) if parent != Path::new("") => parent,
            _ => Path::new("."),
        };

        let root = fs::canonicalize(parent).context(parent.display().to_string())?;

        return Ok(Session {
            units: load_units(&options.project, &root)?,
            work_dir: create_work_dir(&root.join(".onyx"))?,
            options,
            root,
            config_seen: Snapshot::new(),
            project_seen: Snapshot::new(),
            server: None,
            need_restart: true,
        });
    }

    fn modules_dir(&self) -> PathBuf {
        return self.work_dir.join("dev/modules");
    }

    fn config_paths(&self) -> [PathBuf; 1] {
        return [self.root.join("config.json")];
    }

    fn project_paths(&self) -> [PathBuf; 1] {
        return [self.options.project.clone()];
    }

    fn build_all(&mut self) -> Result<(), Error> {
        let dir = self.modules_dir();
        if dir.exists() {
            fs::remove_dir_all(&dir).context(dir.display().to_string())?;
        }

        fs::create_dir_all(&dir).context(dir.display().to_string())?;

        self.need_restart = true;
        for index in 0..self.units.len() {
            self.build(index);
        }

        return Ok(());
    }

    fn build(&mut self, index: usize) {
        if INTERRUPTED.load(Ordering::Relaxed) {
            return;
        }

        let unit = &mut self.units[index];
        let title = format!("Build `{}`", unit.module.name);
        unit.watched = watched_paths(&unit.module.source);
        // Taken before the build, so changes made during it start the next one
        unit.seen = snapshot(&unit.watched);

        log::info(&title);
        let result = unit
            .module
            .lint()
            .and_then(|_| unit.module.library(&self.work_dir))
            .and_then(|library| self.install(index, &library));

        self.units[index].failed = result.is_err();
        match result {
            Ok(changed) => self.need_restart |= changed,
            Err(_) if INTERRUPTED.load(Ordering::Relaxed) => {}
            Err(error) => log::error(&title, &error),
        }
    }

    /// Returns `false` if the same library is already installed
    fn install(&mut self, index: usize, library: &Path) -> Result<bool, Error> {
        let name = self.units[index].module_name(library)?;
        let target = self
            .modules_dir()
            .join(format!("{name}.{}", env::consts::DLL_EXTENSION));

        let taken = self
            .units
            .iter()
            .enumerate()
            .any(|(i, unit)| i != index && unit.installed.as_ref() == Some(&target));
        if taken {
            return Err(err!("module name `{name}` is already used"));
        }

        let previous = self.units[index].installed.replace(target.clone());
        if let Some(previous) = previous.filter(|previous| *previous != target) {
            fs::remove_file(&previous).context(previous.display().to_string())?;
        }

        let content = fs::read(library).context(library.display().to_string())?;
        if fs::read(&target).is_ok_and(|current| current == content) {
            return Ok(false);
        }

        // The running server has the old file mapped, so it must be replaced, not rewritten
        let temp = target.with_extension("tmp");
        fs::write(&temp, content).context(temp.display().to_string())?;
        fs::rename(&temp, &target).context(target.display().to_string())?;
        return Ok(true);
    }

    fn check_changes(&mut self) -> Result<(), Error> {
        if is_changed(&self.project_paths(), &self.project_seen) {
            self.project_seen = snapshot(&self.project_paths());
            match load_units(&self.options.project, &self.root) {
                Ok(units) => {
                    self.units = units;
                    self.build_all()?;
                }
                Err(error) => log::error("Read project", &error),
            }
        }

        if is_changed(&self.config_paths(), &self.config_seen) {
            self.need_restart = true;
        }

        let mut built = false;
        for index in 0..self.units.len() {
            let unit = &self.units[index];
            if is_changed(&unit.watched, &unit.seen) {
                self.need_restart |= self.server.is_none();
                self.build(index);
                built = true;
            }
        }

        if built {
            self.report_kept_server();
        }

        return Ok(());
    }

    fn report_kept_server(&self) {
        if self.server.is_none() || INTERRUPTED.load(Ordering::Relaxed) {
            return;
        }

        if self.units.iter().any(|unit| unit.failed) {
            log::warning("Server keeps running with the previous build");
        } else if !self.need_restart {
            log::ok("Build has not changed, server keeps running");
        }
    }

    fn restart(&mut self) -> Result<(), Error> {
        self.stop();
        self.config_seen = snapshot(&self.config_paths());
        self.need_restart = false;

        let server = Command::new(&self.options.core)
            .arg("--modules")
            .arg(self.modules_dir())
            .current_dir(&self.root)
            .spawn()
            .context(self.options.core.display().to_string())?;
        self.server = Some(server);
        return Ok(());
    }

    fn stop(&mut self) {
        if let Some(mut server) = self.server.take() {
            let _ = server.kill();
            let _ = server.wait();
        }
    }

    fn check_server(&mut self) {
        let status = match self.server.as_mut().map(Child::try_wait) {
            Some(Ok(Some(status))) => status,
            _ => return,
        };

        self.server = None;
        if !INTERRUPTED.load(Ordering::Relaxed) {
            log::warning(&format!("Server stopped ({status}), waiting for changes"));
        }
    }

    fn run(&mut self) -> Result<(), Error> {
        self.project_seen = snapshot(&self.project_paths());
        self.config_seen = snapshot(&self.config_paths());
        self.build_all()?;

        while !INTERRUPTED.load(Ordering::Relaxed) {
            if self.need_restart && self.units.iter().all(|unit| !unit.failed) {
                self.restart()?;
            }

            sleep(POLL_INTERVAL);
            self.check_server();
            self.check_changes()?;
        }

        return Ok(());
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(unix)]
fn handle_signals() {
    extern "C" fn interrupt(_: libc::c_int) {
        INTERRUPTED.store(true, Ordering::Relaxed);
    }

    let handler = interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t;
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        unsafe { libc::signal(signal, handler) };
    }
}

#[cfg(not(unix))]
fn handle_signals() {}

pub fn run(args: &[&str]) -> i32 {
    const HEADLINE: &str = "Run in development mode";

    let mut options = match parse_args(args, &["--project", "--core"]) {
        Ok(options) => options,
        Err(error) => {
            usage_error(HEADLINE, "dev", error);
            return 2;
        }
    };

    // The server starts in the project directory, a name without `/` is searched in PATH
    if options.core.components().count() > 1 {
        options.core = match fs::canonicalize(&options.core) {
            Ok(core) => core,
            Err(error) => {
                let error = Error::from(error).context(options.core.display().to_string());
                log::error(HEADLINE, &error);
                return 1;
            }
        };
    }

    handle_signals();
    let result = Session::new(options).and_then(|mut session| session.run());
    if let Err(error) = result {
        log::error(HEADLINE, &error);
        return 1;
    }

    return 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_files_are_not_watched() {
        let dir = env::temp_dir().join(format!("onyx-dev-{}", std::process::id()));
        fs::create_dir_all(dir.join("src/controllers")).unwrap();
        fs::write(dir.join("src/controllers/a.zig"), "a").unwrap();

        let paths = [dir.join("src"), dir.join("build.zig")];
        let before = snapshot(&paths);
        assert_eq!(before.len(), 1);

        fs::write(dir.join("src/routes.gen.zig"), "a").unwrap();
        fs::write(dir.join("other.zig"), "a").unwrap();
        assert_eq!(snapshot(&paths), before);

        fs::write(dir.join("src/controllers/a.zig"), "ab").unwrap();
        assert_ne!(snapshot(&paths), before);

        fs::write(dir.join("build.zig"), "a").unwrap();
        assert_eq!(snapshot(&paths).len(), 2);

        fs::remove_dir_all(&dir).unwrap();
    }
}
