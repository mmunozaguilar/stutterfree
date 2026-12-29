//! Updates of the AppImage from inside the app. Each release carries `version.signed`: an Ed25519 signature (64 bytes)
//! followed by a JSON with the version, size and SHA-256 of its AppImage. Nothing that isn't signed is installed.

use anyhow::{bail, ensure, Context, Result};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// Its private half never enters the repository (see publish.sh).
const KEY: &[u8; 32] = include_bytes!("../../../assets/update.pub");
const RELEASES: &str = "https://github.com/mmunozaguilar/stutterfree/releases";

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Release {
    pub version: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Default)]
pub enum Update {
    #[default]
    None,
    /// `error`: why the last try to install it failed
    Available { release: Release, error: Option<String> },
    Downloading { release: Release, done: u64 },
    /// The new AppImage is in place; it runs from the next start.
    Installed { version: String },
}

/// The AppImage this app runs from; None in a source build or a distribution's package, which update their own way.
pub fn appimage() -> Option<PathBuf> {
    // a program started from another AppImage (an editor, a terminal) inherits its APPIMAGE: that one isn't ours
    let mounted = PathBuf::from(std::env::var_os("APPDIR").filter(|d| !d.is_empty())?).canonicalize().ok()?;
    if !std::env::current_exe().ok()?.starts_with(mounted) {
        return None;
    }
    std::env::var_os("APPIMAGE").map(PathBuf::from).filter(|p| p.is_file())
}

/// `STUTTERFREE_UPDATE_URL` replaces the releases page (tests); what it serves must be signed all the same.
fn releases() -> String {
    std::env::var("STUTTERFREE_UPDATE_URL").unwrap_or_else(|_| RELEASES.into())
}

/// The published release when it's newer than this app.
pub fn check() -> Result<Option<Release>> {
    let mut signed = Vec::new();
    let mut curl = curl(&format!("{}/latest/download/version.signed", releases()))?;
    curl.stdout.take().context("curl has no output")?.take(64 * 1024).read_to_end(&mut signed)?;
    finish(curl)?;
    newer(&signed, KEY, crate::paths::VERSION)
}

/// Downloads `release`, checks it and puts it in the place (and name, so menu entries keep working) of `appimage`.
pub fn install(release: &Release, appimage: &Path, progress: impl FnMut(u64)) -> Result<()> {
    let v = &release.version;
    install_from(&format!("{}/download/v{v}/StutterFree-{v}-x86_64.AppImage", releases()), release, appimage, progress)
}

fn number(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.').map(|p| p.parse().ok());
    let n = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(n)
}

fn newer(signed: &[u8], key: &[u8; 32], mine: &str) -> Result<Option<Release>> {
    let (signature, json) = signed.split_first_chunk::<64>().context("the update list is cut short")?;
    VerifyingKey::from_bytes(key)?
        .verify_strict(json, &Signature::from_bytes(signature))
        .context("the update list isn't signed by StutterFree")?;
    let release: Release = serde_json::from_slice(json)?;
    let theirs = number(&release.version).context("the update list has a wrong version")?;
    Ok((Some(theirs) > number(mine)).then_some(release))
}

fn curl(url: &str) -> Result<Child> {
    Command::new("curl")
        // gives up when it can't connect in 15 s or nothing arrives for 30 s
        .args(["-sSfL", "--proto", "=http,https", "--connect-timeout", "15", "--speed-limit", "1", "--speed-time", "30", "-A", "stutterfree", "--", url])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("couldn't run curl, which downloads the updates")
}

fn finish(curl: Child) -> Result<()> {
    let out = curl.wait_with_output()?;
    ensure!(out.status.success(), "the download failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

fn install_from(url: &str, release: &Release, appimage: &Path, progress: impl FnMut(u64)) -> Result<()> {
    let name = appimage.file_name().context("the AppImage has no name")?.to_string_lossy();
    // same folder, so the rename is atomic. shortcut: quitting halfway leaves this file behind; clean it if it bothers
    let part = appimage.with_file_name(format!(".{name}.{}.part", std::process::id()));
    let done = download(url, release, &part, progress)
        .and_then(|_| std::fs::rename(&part, appimage).with_context(|| format!("couldn't replace {}", appimage.display())));
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

fn download(url: &str, release: &Release, part: &Path, mut progress: impl FnMut(u64)) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut file = std::fs::File::create(part).with_context(|| format!("couldn't write in {}", part.parent().unwrap_or(part).display()))?;
    let mut curl = curl(url)?;
    // one byte over the signed size is enough to know it's wrong
    let mut body = curl.stdout.take().context("curl has no output")?.take(release.size.saturating_add(1));
    let (mut hash, mut done, mut buf) = (Sha256::new(), 0, vec![0; 64 * 1024]);
    let copied = loop {
        match body.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                if let Err(e) = file.write_all(&buf[..n]) {
                    break Err(e);
                }
                hash.update(&buf[..n]);
                done += n as u64;
                progress(done);
            }
            Err(e) => break Err(e),
        }
    };
    drop(body); // a curl that still has data to write ends here
    let finished = finish(curl);
    copied.context("couldn't save the update")?;
    if done <= release.size {
        finished?;
    }
    if done != release.size || hex::encode(hash.finalize()) != release.sha256 {
        bail!("the downloaded file isn't the one that was published");
    }
    file.set_permissions(std::fs::Permissions::from_mode(0o755))?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use std::net::TcpListener;

    fn signed(json: &str) -> (Vec<u8>, [u8; 32]) {
        let key = SigningKey::from_bytes(&[7; 32]);
        ([&key.sign(json.as_bytes()).to_bytes()[..], json.as_bytes()].concat(), key.verifying_key().to_bytes())
    }

    /// Serves `body` once over HTTP.
    fn serve(body: &'static [u8]) -> String {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/app", server.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            let _ = s.read(&mut [0; 4096]);
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = s.write_all(body);
        });
        url
    }

    fn release(body: &[u8]) -> Release {
        Release { version: "0.10.0".into(), size: body.len() as u64, sha256: hex::encode(Sha256::digest(body)) }
    }

    #[test]
    fn only_a_signed_newer_version_is_offered() {
        let (list, key) = signed(r#"{"version":"0.10.0","size":3,"sha256":"aa"}"#);
        assert_eq!(newer(&list, &key, "0.9.9").unwrap().unwrap().version, "0.10.0");
        assert_eq!(newer(&list, &key, "0.10.0").unwrap(), None);
        assert_eq!(newer(&list, &key, "1.0.0").unwrap(), None);
        assert!(newer(&list, KEY, "0.9.9").is_err(), "another key");
        for i in [0, 70, list.len() - 1] {
            let mut bad = list.clone();
            bad[i] ^= 1;
            assert!(newer(&bad, &key, "0.9.9").is_err(), "changed byte {i}");
        }
        assert!(newer(&list[..40], &key, "0.9.9").is_err());
        let (list, key) = signed(r#"{"version":"9.9.9/../x","size":3,"sha256":"aa"}"#);
        assert!(newer(&list, &key, "0.9.9").is_err());
    }

    #[test]
    fn installs_in_place_and_keeps_the_old_one_when_the_download_is_wrong() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("My StutterFree.AppImage");
        std::fs::write(&app, "old").unwrap();
        let good = release(b"new version");

        for body in [&b"new versioX"[..], b"new", b"new version and more"] {
            assert!(install_from(&serve(body), &good, &app, |_| {}).is_err());
            assert_eq!(std::fs::read(&app).unwrap(), b"old");
        }
        assert!(install_from("http://127.0.0.1:1/app", &good, &app, |_| {}).is_err());

        let mut last = 0;
        install_from(&serve(b"new version"), &good, &app, |n| last = n).unwrap();
        assert_eq!(last, good.size);
        assert_eq!(std::fs::read(&app).unwrap(), b"new version");
        assert_eq!(app.metadata().unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no leftovers");
    }
}
