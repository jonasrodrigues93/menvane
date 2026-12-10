use menvane_adapters::home_dir;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Paths {
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
}

impl Paths {
    pub fn from_env() -> Self {
        if let Some(h) = std::env::var_os("MENVANE_HOME") {
            let h = PathBuf::from(h);
            return Self { data_dir: h.clone(), state_dir: h };
        }
        let home = home_dir();
        if cfg!(target_os = "macos") {
            let base = home.join("Library/Application Support/menvane");
            return Self { data_dir: base.clone(), state_dir: base };
        }
        let xdg = |var: &str, default: &str| {
            std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(default))
        };
        Self {
            data_dir: xdg("XDG_DATA_HOME", ".local/share").join("menvane"),
            state_dir: xdg("XDG_STATE_HOME", ".local/state").join("menvane"),
        }
    }

    pub fn db(&self) -> PathBuf {
        self.data_dir.join("events.db")
    }

    pub fn socket(&self) -> PathBuf {
        std::env::var_os("MENVANE_SOCKET").map(PathBuf::from).unwrap_or_else(|| self.state_dir.join("menvane.sock"))
    }

    pub fn hook_log(&self) -> PathBuf {
        self.state_dir.join("hook.log")
    }
}
