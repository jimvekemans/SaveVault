//! Finds the git program SaveVault runs.
//!
//! Release packages ship their own git next to the app, so users need nothing else installed,
//! and that copy is always preferred: it is the one CI tested, and on macOS it avoids
//! `/usr/bin/git`, which only asks to install the Xcode tools. Developer builds have no bundled
//! copy and use git from PATH.

use crate::models::Platform;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// CA certificate bundles of the common Linux distributions, most common first. The git in the
/// AppImage comes from Ubuntu, whose libcurl only knows the Debian location.
const LINUX_CA_BUNDLES: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/ssl/cert.pem",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitSource {
    /// The copy shipped inside the SaveVault package.
    Bundled,
    /// Whatever `git` the PATH finds.
    SystemPath,
}

#[derive(Debug)]
pub struct GitProgram {
    pub path: PathBuf,
    pub source: GitSource,
    env: Vec<(&'static str, OsString)>,
    version: OnceLock<Option<String>>,
}

impl GitProgram {
    fn on_path() -> Self {
        GitProgram::new(PathBuf::from("git"), GitSource::SystemPath, Vec::new())
    }

    fn new(
        path: PathBuf,
        source: GitSource,
        env: Vec<(&'static str, OsString)>,
    ) -> Self {
        GitProgram {
            path,
            source,
            env,
            version: OnceLock::new(),
        }
    }

    /// A command for this git with the environment the bundled copy needs. The environment is
    /// set on the command only, so games and other programs SaveVault starts never see it.
    pub fn command(&self) -> Command {
        let mut cmd = Command::new(&self.path);
        cmd.envs(self.env.iter().map(|(key, value)| (key, value)));
        cmd
    }

    /// `git version 2.43.0` reduced to `2.43.0`; None when this git cannot be run.
    pub fn version(&self) -> Option<&str> {
        self.version
            .get_or_init(|| read_git_version(self))
            .as_deref()
    }

    /// For logs and `status`: "bundled git 2.43.0", "git 2.47.1 from PATH" or why there is none.
    pub fn describe(&self) -> String {
        match (self.source, self.version()) {
            (GitSource::Bundled, Some(v)) => format!("bundled git {v}"),
            (GitSource::Bundled, None) => {
                format!("bundled git at {} does not run", self.path.display())
            }
            (GitSource::SystemPath, Some(v)) => format!("git {v} from PATH"),
            (GitSource::SystemPath, None) => {
                "no git found: install git, or use a release package (it includes git)"
                    .to_string()
            }
        }
    }
}

/// The git SaveVault uses, found once per run.
pub fn git_program() -> &'static GitProgram {
    static PROGRAM: OnceLock<GitProgram> = OnceLock::new();
    PROGRAM.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|exe| {
                locate_bundled_git(&exe, Platform::current(), LINUX_CA_BUNDLES)
            })
            .unwrap_or_else(GitProgram::on_path)
    })
}

/// Looks for the git a release package ships, relative to the SaveVault executable:
/// - Windows zip: `git\cmd\git.exe` next to the exe (MinGit)
/// - macOS app: `Contents/Resources/git/bin/git` (built with a relocatable prefix)
/// - Linux AppImage: `usr/lib/git/bin/git`, with its helpers and templates beside it
pub fn locate_bundled_git(
    exe: &Path,
    platform: Platform,
    ca_bundles: &[&str],
) -> Option<GitProgram> {
    let exe_dir = exe.parent()?;
    let program = match platform {
        Platform::Windows => GitProgram::new(
            exe_dir.join("git").join("cmd").join("git.exe"),
            GitSource::Bundled,
            Vec::new(),
        ),
        Platform::MacOs => GitProgram::new(
            exe_dir.join("../Resources/git/bin/git"),
            GitSource::Bundled,
            Vec::new(),
        ),
        Platform::Linux => {
            prepare_appimage_git(&exe_dir.join("../lib/git"), ca_bundles)
        }
    };
    program.path.is_file().then_some(program)
}

/// Ubuntu's git has its helper and template folders compiled in as /usr/... paths, so the
/// AppImage copy is pointed at its own folders, and at the CA bundle this distribution has.
fn prepare_appimage_git(git_dir: &Path, ca_bundles: &[&str]) -> GitProgram {
    let mut env: Vec<(&'static str, OsString)> = vec![
        (
            "GIT_EXEC_PATH",
            git_dir.join("libexec/git-core").into_os_string(),
        ),
        (
            "GIT_TEMPLATE_DIR",
            git_dir.join("templates").into_os_string(),
        ),
    ];
    if let Some(bundle) = ca_bundles.iter().map(Path::new).find(|p| p.is_file()) {
        env.push(("GIT_SSL_CAINFO", bundle.as_os_str().to_owned()));
    }
    GitProgram::new(git_dir.join("bin/git"), GitSource::Bundled, env)
}

fn read_git_version(program: &GitProgram) -> Option<String> {
    let out = program
        .command()
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.trim().strip_prefix("git version ").map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn create_file(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }

    fn env_of(program: &GitProgram, key: &str) -> Option<String> {
        program
            .env
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string_lossy().to_string())
    }

    #[test]
    fn the_windows_zip_git_is_found_next_to_the_exe() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("save_game_manager.exe");
        assert!(locate_bundled_git(&exe, Platform::Windows, &[]).is_none());

        create_file(&dir.path().join("git/cmd/git.exe"));
        let program = locate_bundled_git(&exe, Platform::Windows, &[]).unwrap();
        assert_eq!(program.source, GitSource::Bundled);
        assert!(program.env.is_empty());
    }

    #[test]
    fn the_macos_app_git_is_found_in_resources() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir
            .path()
            .join("SaveVault.app/Contents/MacOS/save_game_manager");
        create_file(&exe);
        assert!(locate_bundled_git(&exe, Platform::MacOs, &[]).is_none());

        create_file(
            &dir.path()
                .join("SaveVault.app/Contents/Resources/git/bin/git"),
        );
        assert!(
            locate_bundled_git(&exe, Platform::MacOs, &[])
                .unwrap()
                .path
                .is_file()
        );
    }

    #[test]
    fn the_appimage_git_gets_its_own_helpers_and_the_first_ca_bundle_present() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("usr/bin/save_game_manager");
        create_file(&exe);
        create_file(&dir.path().join("usr/lib/git/bin/git"));
        let missing = dir.path().join("missing.crt");
        let present = dir.path().join("ca-bundle.crt");
        let also_present = dir.path().join("cert.pem");
        create_file(&present);
        create_file(&also_present);
        let bundles = [
            missing.to_str().unwrap(),
            present.to_str().unwrap(),
            also_present.to_str().unwrap(),
        ];

        let program = locate_bundled_git(&exe, Platform::Linux, &bundles).unwrap();
        let exec_path = PathBuf::from(env_of(&program, "GIT_EXEC_PATH").unwrap());
        assert!(exec_path.ends_with("lib/git/libexec/git-core"));
        assert!(
            env_of(&program, "GIT_TEMPLATE_DIR")
                .unwrap()
                .ends_with("templates")
        );
        assert_eq!(
            env_of(&program, "GIT_SSL_CAINFO").as_deref(),
            present.to_str()
        );
    }

    #[test]
    fn the_appimage_git_leaves_the_ca_bundle_alone_when_none_is_known() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("usr/bin/save_game_manager");
        create_file(&exe);
        create_file(&dir.path().join("usr/lib/git/bin/git"));
        let program = locate_bundled_git(&exe, Platform::Linux, &[]).unwrap();
        assert!(env_of(&program, "GIT_SSL_CAINFO").is_none());
    }

    #[test]
    fn the_command_carries_the_bundled_environment_only() {
        let bundled = GitProgram::new(
            PathBuf::from("/x/git"),
            GitSource::Bundled,
            vec![("GIT_EXEC_PATH", "/x/core".into())],
        );
        let cmd = bundled.command();
        assert_eq!(cmd.get_program(), "/x/git");
        assert_eq!(cmd.get_envs().count(), 1);

        let on_path = GitProgram::on_path().command();
        assert_eq!(on_path.get_program(), "git");
        assert_eq!(on_path.get_envs().count(), 0);
    }

    #[test]
    fn a_git_that_does_not_run_is_described_as_such() {
        let missing = GitProgram::new(
            PathBuf::from("/nonexistent/git"),
            GitSource::SystemPath,
            Vec::new(),
        );
        assert!(missing.version().is_none());
        assert!(missing.describe().starts_with("no git found"));
    }
}
