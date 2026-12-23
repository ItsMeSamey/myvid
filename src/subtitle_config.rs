//! Private per-user OpenSubtitles application configuration.
//! No credential is compiled into the publicly distributed player.
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const MAX: u64 = 48 * 1024;
#[derive(Clone)]
pub(crate) struct Profile {
    pub key: String,
    pub user_agent: String,
    pub accept: String,
    pub content_type: String,
    pub authorization_prefix: String,
}
impl Default for Profile {
    fn default() -> Self {
        Self {
            key: String::new(),
            user_agent: format!(
                "MyVid v{}",
                option_env!("CARGO_PKG_VERSION").unwrap_or("0.1.0")
            ),
            accept: "application/json".into(),
            content_type: "application/json".into(),
            authorization_prefix: "Bearer".into(),
        }
    }
}
impl Profile {
    pub fn valid(&self) -> bool {
        !self.key.is_empty()
            && self.key.len() <= 8192
            && self.key.bytes().all(|b| b > 32 && b < 127)
            && [
                &self.user_agent,
                &self.accept,
                &self.content_type,
                &self.authorization_prefix,
            ]
            .into_iter()
            .all(|s| {
                !s.trim().is_empty() && s.len() <= 8192 && s.bytes().all(|b| (32..127).contains(&b))
            })
    }
    fn parse(data: &str) -> Option<Self> {
        let mut fields = data.split_terminator('\n');
        if fields.next()? != "myvid-subtitles-v1" {
            return None;
        }
        let profile = Self {
            key: fields.next()?.to_owned(),
            user_agent: fields.next()?.to_owned(),
            accept: fields.next()?.to_owned(),
            content_type: fields.next()?.to_owned(),
            authorization_prefix: fields.next()?.to_owned(),
        };
        (fields.next().is_none() && profile.valid()).then_some(profile)
    }
}
fn path() -> Option<PathBuf> {
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".config"))
        })?;
    Some(root.join("myvid/subtitles.credentials"))
}
fn secure_open(path: &Path) -> Option<File> {
    // Linux O_NOFOLLOW | O_NONBLOCK: reject symlinks and never block on a FIFO.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(0x20000 | 0x800)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    (meta.is_file()
        && meta.uid() == unsafe { geteuid() }
        && meta.mode() & 0o7777 == 0o600
        && meta.len() <= MAX)
        .then_some(file)
}
fn load_path(path: &Path) -> Option<Profile> {
    let file = secure_open(path)?;
    let mut text = String::new();
    file.take(MAX + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 <= MAX)
        .then(|| Profile::parse(&text))
        .flatten()
}
pub(crate) fn load() -> Profile {
    path().and_then(|p| load_path(&p)).unwrap_or_default()
}
fn install_path(path: &Path, profile: &Profile) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if !profile.valid() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let parent = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(
        ".subtitle-{}-{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        writeln!(
            file,
            "myvid-subtitles-v1\n{}\n{}\n{}\n{}\n{}",
            profile.key,
            profile.user_agent,
            profile.accept,
            profile.content_type,
            profile.authorization_prefix
        )?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}
#[allow(dead_code)]
pub(crate) fn install(profile: &Profile) -> std::io::Result<()> {
    install_path(&path().ok_or(std::io::ErrorKind::NotFound)?, profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    #[test]
    fn private_seed_round_trip_and_permissions() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp")
            .join(format!("subtitle-profile-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let p = root.join("credentials");
        let fixture = Profile {
            key: "mock-key".into(),
            user_agent: "Fixture v1".into(),
            accept: "application/json".into(),
            content_type: "application/json".into(),
            authorization_prefix: "Bearer ".into(),
        };
        install_path(&p, &fixture).unwrap();
        let loaded = load_path(&p).unwrap();
        assert!(
            loaded.key == fixture.key
                && loaded.user_agent == fixture.user_agent
                && loaded.authorization_prefix == fixture.authorization_prefix
        );
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_path(&p).is_none());
        install_path(&p, &fixture).unwrap();
        let link = root.join("link");
        symlink(&p, &link).unwrap();
        assert!(load_path(&link).is_none());
        fs::write(&p, "invalid\n").unwrap();
        assert!(load_path(&p).is_none());
        fs::remove_dir_all(root).unwrap();
    }
}
