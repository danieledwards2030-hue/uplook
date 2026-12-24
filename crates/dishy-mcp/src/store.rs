//! The server's folder: its key, the locked login, and when speed tests ran.

use age::secrecy::ExposeSecret;
use dishy_cloud::Session;
use dishy_mcp::{Key, new_key};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

pub struct Store {
    folder: PathBuf,
    key: Key,
}

/// Held while the folder is in use. An agent may start several servers at once.
pub struct Lock(#[allow(dead_code)] File);

fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

pub fn folder() -> Result<PathBuf, String> {
    if let Some(folder) = std::env::var_os("STARLINK_MCP_HOME") {
        return Ok(folder.into());
    }
    let home = std::env::home_dir().ok_or("no home folder; set STARLINK_MCP_HOME")?;
    Ok(home.join(".config").join("starlink-mcp"))
}

impl Store {
    /// Open the folder, making it and its key the first time.
    pub fn create() -> Result<Self, String> {
        let folder = folder()?;
        fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        fs::set_permissions(&folder, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .map_err(|e| e.to_string())?;
        let made =
            private(OpenOptions::new().write(true).create_new(true)).open(folder.join("key"));
        match made {
            Ok(mut file) => file
                .write_all(new_key().to_string().expose_secret().as_bytes())
                .map_err(|e| e.to_string())?,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.to_string()),
        }
        Self::load()
    }

    pub fn load() -> Result<Self, String> {
        let folder = folder()?;
        let key = fs::read_to_string(folder.join("key"))
            .map_err(|_| "This server is not set up. Run `starlink-mcp setup` first.")?;
        let key = key
            .trim()
            .parse()
            .map_err(|_| "This server's key file is damaged.")?;
        Ok(Self { folder, key })
    }

    pub fn public_key(&self) -> String {
        self.key.to_public().to_string()
    }

    pub fn lock(&self) -> Result<Lock, String> {
        let path = self.folder.join("lock");
        let file = private(OpenOptions::new().write(true).create(true).truncate(false)).open(path);
        let file = file.map_err(|e| e.to_string())?;
        file.lock().map_err(|e| e.to_string())?;
        Ok(Lock(file))
    }

    /// Replaced whole, so that a crash cannot leave half a file.
    fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let partial = self.folder.join(format!("{name}.new"));
        let write = || {
            let mut options = OpenOptions::new();
            let mut file =
                private(options.write(true).create(true).truncate(true)).open(&partial)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            fs::rename(&partial, self.folder.join(name))
        };
        write().map_err(|error| format!("could not save {name}: {error}"))
    }

    pub fn sealed_login(&self) -> Option<Vec<u8>> {
        fs::read(self.folder.join("login.age")).ok()
    }

    pub fn open_login(&self, sealed: &[u8]) -> Result<Session, String> {
        dishy_mcp::open(sealed, &self.key)
    }

    /// Returns what was written, to recognise it by.
    pub fn save_login(&self, session: &Session) -> Result<Vec<u8>, String> {
        let sealed = dishy_mcp::seal(session, &self.key.to_public())?;
        self.write("login.age", &sealed)?;
        Ok(sealed)
    }

    pub fn read_login_file(&self, path: &Path) -> Result<Session, String> {
        let sealed = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        self.open_login(&sealed)
    }

    /// An unreadable record is an error, not an empty one: it is what limits tests.
    pub fn speed_tests(&self) -> Result<Vec<Value>, String> {
        match fs::read(self.folder.join("speed-tests.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| "speed-tests.json in the server's folder is damaged".into()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error.to_string()),
        }
    }

    pub fn save_speed_tests(&self, tests: &[Value]) -> Result<(), String> {
        self.write(
            "speed-tests.json",
            Value::from(tests).to_string().as_bytes(),
        )
    }
}
