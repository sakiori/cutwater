//! What cutwater's own npm packages are made of. The script that stages them
//! for publication, .gitlab/scripts/stage-npm.sh, is run with `sh` in a copy
//! of the repository's layout, with a stand-in for `cutwater released`; the
//! launcher of the package `cutwater` with Node.js as on each platform.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const TARGETS: [(&str, &str); 3] = [
    ("x86_64-unknown-linux-musl", "linux-x64"),
    ("aarch64-unknown-linux-musl", "linux-arm64"),
    ("aarch64-apple-darwin", "darwin-arm64"),
];

/// The repository's layout for stage-npm.sh at version 0.1.0, with a
/// `cutwater` whose `released` prints `released`, or fails when it is
/// `None`.
struct Layout {
    dir: tempfile::TempDir,
}

impl Layout {
    fn new(released: Option<&str>) -> Layout {
        let layout = Layout {
            dir: tempfile::tempdir().unwrap(),
        };
        let root = layout.root();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"cutwater\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(root.join("LICENSE"), "MIT\n").unwrap();
        std::fs::create_dir_all(root.join("npm/cutwater")).unwrap();
        for (_, platform) in TARGETS {
            std::fs::create_dir_all(root.join(format!("npm/cutwater-bin-{platform}"))).unwrap();
        }
        let script = match released {
            Some(released) => {
                format!("#!/bin/sh\n[ \"$1\" = released ] || exit 9\nprintf '{released}'\n")
            }
            None => "#!/bin/sh\necho 'cutwater ran' >&2\nexit 9\n".to_string(),
        };
        let fake = root.join("bin/cutwater");
        std::fs::write(&fake, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        layout
    }

    fn root(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }

    /// The release archives of every target in dist/.
    fn archives(&self) {
        std::fs::create_dir_all(self.root().join("dist")).unwrap();
        for (target, _) in TARGETS {
            let file = std::fs::File::create(
                self.root()
                    .join(format!("dist/cutwater-0.1.0-{target}.tar.gz")),
            )
            .unwrap();
            let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
                file,
                flate2::Compression::default(),
            ));
            for name in [
                "cutwater",
                "THIRD-PARTY-NOTICES.txt",
                "RUST-LIBRARY-COPYRIGHT.html",
            ] {
                let content = format!("{name} of {target}\n");
                let mut header = tar::Header::new_gnu();
                header.set_size(content.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                archive
                    .append_data(&mut header, name, content.as_bytes())
                    .unwrap();
            }
            archive.into_inner().unwrap().finish().unwrap();
        }
    }

    fn stage(&self, env: &[(&str, &str)]) -> Output {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join(".gitlab/scripts/stage-npm.sh");
        let path = format!(
            "{}:{}",
            self.root().join("bin").display(),
            std::env::var("PATH").unwrap()
        );
        Command::new("sh")
            .arg(script)
            .current_dir(self.root())
            .env_remove("CI_MERGE_REQUEST_IID")
            .env("PATH", path)
            .envs(env.iter().copied())
            .output()
            .unwrap()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A default branch pipeline in which `cutwater released` names nothing, a
/// later commit's or one that no push started, has no archives and publishes
/// nothing: it stages nothing and passes, so that its cutwater-publish runs
/// its checks.
#[test]
fn nothing_to_publish_stages_nothing() {
    let layout = Layout::new(Some(""));
    let output = layout.stage(&[]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains("this pipeline releases nothing"));
    assert!(
        !layout
            .root()
            .join("npm/cutwater-bin-linux-x64/cutwater")
            .exists()
    );
}

/// The release commit's pipeline fails without its archives.
#[test]
fn release_without_its_archives_fails() {
    let layout = Layout::new(Some("cutwater 0.1.0 cargo\\ncutwater-npm 0.1.0 npm\\n"));
    let output = layout.stage(&[]);
    assert!(!output.status.success());
    assert!(
        text(&output.stderr)
            .contains("dist/ lacks cutwater-0.1.0-x86_64-unknown-linux-musl.tar.gz"),
        "{}",
        text(&output.stderr)
    );
}

/// The release merge request's pipeline always stages, without asking
/// which units the commit releases.
#[test]
fn release_merge_request_stages_every_platform_package() {
    let layout = Layout::new(None);
    layout.archives();
    let output = layout.stage(&[("CI_MERGE_REQUEST_IID", "5")]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    for (target, platform) in TARGETS {
        let package = layout.root().join(format!("npm/cutwater-bin-{platform}"));
        for name in [
            "cutwater",
            "THIRD-PARTY-NOTICES.txt",
            "RUST-LIBRARY-COPYRIGHT.html",
        ] {
            assert_eq!(
                std::fs::read_to_string(package.join(name)).unwrap(),
                format!("{name} of {target}\n")
            );
        }
        assert_eq!(
            std::fs::read_to_string(package.join("LICENSE")).unwrap(),
            "MIT\n"
        );
    }
    assert!(layout.root().join("npm/cutwater/LICENSE").exists());
}

/// What the launcher says on a platform without an installed platform
/// package, as Node.js names the platform.
fn launch(platform: &str, arch: &str) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let pretend = dir.path().join("platform.js");
    std::fs::write(
        &pretend,
        format!(
            "Object.defineProperty(process, \"platform\", {{ value: \"{platform}\" }});\n\
             Object.defineProperty(process, \"arch\", {{ value: \"{arch}\" }});\n"
        ),
    )
    .unwrap();
    Command::new("node")
        .arg("--require")
        .arg(&pretend)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("npm/cutwater/bin/cutwater.js"))
        .arg("--version")
        .output()
        .unwrap()
}

#[test]
fn launcher_names_what_a_machine_lacks() {
    for (platform, arch, message) in [
        (
            "darwin",
            "x64",
            "cutwater has no binary for Macs on Intel; `cargo install --locked cutwater` builds one.",
        ),
        (
            "win32",
            "x64",
            "cutwater has no executable for win32 x64; it runs on darwin arm64, linux arm64, \
             linux x64.",
        ),
        (
            "darwin",
            "arm64",
            "@sakiori/cutwater-bin-darwin-arm64 is not installed, which holds cutwater for \
             darwin arm64.",
        ),
    ] {
        let output = launch(platform, arch);
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(stderr.starts_with(message), "{stderr}");
    }
}
