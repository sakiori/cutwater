//! The signature of a release's checksums: a Sigstore bundle of
//! `SHA256SUMS` that cosign makes with the CI job's ID token, so that it
//! names the pipeline that released the files.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::adapter::{self, COSIGN_ID_TOKEN};
use crate::assets::{CHECKSUMS, SIGNATURE};

/// The variable from which cosign takes an ID token.
const COSIGN_READS: &str = "SIGSTORE_ID_TOKEN";

/// Signs and verifies with one cosign, as one pipeline.
pub struct Signer {
    cosign: PathBuf,
    /// The pipeline, as Sigstore's certificate names it.
    pub identity: String,
    /// The GitLab instance, which issues the ID token.
    issuer: String,
}

impl Signer {
    /// The signer that runs `cosign`, a path or a name on the `PATH`, as
    /// this job's pipeline of `branch`. The certificate names the pipeline
    /// by the project and its CI configuration file, whichever file defines
    /// the job.
    pub fn new(cosign: &Path, branch: &str) -> Result<Signer> {
        let cosign = Self::program(cosign)?;
        let variable = |name: &str| {
            set(name).with_context(|| {
                format!(
                    "signing {CHECKSUMS} needs {name}, which GitLab sets in every job: a release \
                     is signed as the pipeline that makes it"
                )
            })
        };
        let server = variable("CI_SERVER_URL")?;
        let issuer = server.trim_end_matches('/').to_string();
        Ok(Signer {
            cosign,
            identity: format!(
                "{issuer}/{}//{}@refs/heads/{branch}",
                variable("CI_PROJECT_PATH")?,
                variable("CI_CONFIG_PATH")?
            ),
            issuer,
        })
    }

    /// The path of `cosign`; fails where it is no program.
    pub fn program(cosign: &Path) -> Result<PathBuf> {
        which::which(cosign).with_context(|| {
            format!(
                "signing {CHECKSUMS} needs cosign, and `{}` is no program",
                cosign.display()
            )
        })
    }

    /// Fails where the job has no ID token to sign with. Without one cosign
    /// would ask for a person in a browser.
    pub fn check_token() -> Result<()> {
        if set(COSIGN_ID_TOKEN).is_none() {
            bail!(
                "signing {CHECKSUMS} needs the job's ID token {COSIGN_ID_TOKEN}, with the \
                 audience `sigstore`, which this run does not have; the CI component gives it to \
                 `cutwater-publish` with the input `sign-checksums`"
            );
        }
        Ok(())
    }

    /// The bundle that signs `checksums`, verified against the pipeline's
    /// identity, so that whoever verifies it later can; `dir` is an empty
    /// directory to work in.
    pub fn sign(&self, dir: &Path, checksums: &[u8]) -> Result<Vec<u8>> {
        Self::check_token()?;
        let (file, bundle) = (dir.join(CHECKSUMS), dir.join(SIGNATURE));
        write(&file, checksums)?;
        let mut command = self.command();
        if let Some(token) = std::env::var_os(COSIGN_ID_TOKEN) {
            command.env(COSIGN_READS, token);
        }
        command
            .args(["sign-blob", "--yes", "--bundle"])
            .arg(&bundle)
            .arg(&file);
        if let Err(problem) = run(command) {
            let expiry = adapter::id_token_expiry(COSIGN_ID_TOKEN)
                .map(|expiry| format!("{expiry}; "))
                .unwrap_or_default();
            bail!("{expiry}`cosign sign-blob` failed: {problem}");
        }
        self.verify_files(&bundle, &file)?;
        std::fs::read(&bundle).context("cannot read the bundle that cosign wrote")
    }

    /// Fails unless cosign confirms that `bundle` signs `checksums` as this
    /// pipeline; `dir` is an empty directory to work in. A failure is no
    /// proof against the bundle: cosign exits alike when it cannot reach
    /// Sigstore's trust root.
    pub fn verify(&self, dir: &Path, checksums: &[u8], bundle: &[u8]) -> Result<()> {
        let (file, signature) = (dir.join(CHECKSUMS), dir.join(SIGNATURE));
        write(&file, checksums)?;
        write(&signature, bundle)?;
        self.verify_files(&signature, &file)
    }

    fn verify_files(&self, bundle: &Path, file: &Path) -> Result<()> {
        let mut command = self.command();
        command
            .args(["verify-blob", "--bundle"])
            .arg(bundle)
            .args(["--certificate-identity", &self.identity])
            .args(["--certificate-oidc-issuer", &self.issuer])
            .arg(file);
        run(command).map_err(|problem| {
            anyhow::anyhow!(
                "`cosign verify-blob` for a signature of {CHECKSUMS} by {} failed: {problem}",
                self.identity
            )
        })
    }

    /// cosign without any credential of the job.
    fn command(&self) -> Command {
        let mut command = Command::new(&self.cosign);
        adapter::without_cargo_tokens(&mut command);
        adapter::without_job_credentials(&mut command);
        command
    }
}

fn run(mut command: Command) -> Result<(), String> {
    let output = command
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|err| format!("cannot run cosign: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(adapter::tool_message(&output))
    }
}

fn write(file: &Path, content: &[u8]) -> Result<()> {
    std::fs::write(file, content).with_context(|| format!("cannot write {}", file.display()))
}

/// The value of the environment variable `name`; `None` for one that is
/// unset or empty.
fn set(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}
