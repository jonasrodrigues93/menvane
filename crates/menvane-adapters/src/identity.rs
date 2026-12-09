//! Context identity: the project key and name of a working directory.
//!
//! The nearest `.menvane.toml` marker or git repository going up from the directory decides the key.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

const MARKER_FILE: &str = ".menvane.toml";

/// Project of a working directory. `key` identifies the project; `name` is for display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub key: String,
    pub name: String,
}

/// A file a resolution looked at, with its modification time then (`None` when absent).
type Stamp = (PathBuf, Option<SystemTime>);

struct Cached {
    project: Project,
    consulted: Vec<Stamp>,
}

static CACHE: OnceLock<Mutex<HashMap<(String, String), Cached>>> = OnceLock::new();

/// Project of `cwd` as seen from `machine`. `None` only for an empty cwd.
///
/// Answers are cached per cwd. An entry is reused only while every file it consulted (markers and
/// `.git` entries from the cwd up to the answer) is unchanged, so a marker or repository created
/// later is seen without a restart.
pub fn resolve(cwd: &str, machine: &str) -> Option<Project> {
    if cwd.is_empty() {
        return None;
    }
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (cwd.to_string(), machine.to_string());
    if let Ok(map) = cache.lock()
        && let Some(entry) = map.get(&key)
        && entry.consulted.iter().all(|(path, stamp)| stamp_of(path) == *stamp)
    {
        return Some(entry.project.clone());
    }
    let (project, consulted) = discover(cwd, machine);
    if let Ok(mut map) = cache.lock() {
        map.insert(key, Cached { project: project.clone(), consulted });
    }
    Some(project)
}

/// Name to show for a project key: the stored name, else the last path segment of a path-based key.
pub fn display_name(key: &str, name: Option<&str>) -> String {
    if let Some(name) = name.filter(|name| !name.is_empty()) {
        return name.to_string();
    }
    if key.starts_with("cwd:") || key.starts_with("legacy:") {
        return key.rsplit('/').find(|segment| !segment.is_empty()).unwrap_or(key).to_string();
    }
    key.to_string()
}

fn discover(cwd: &str, machine: &str) -> (Project, Vec<Stamp>) {
    let given = Path::new(cwd);
    let real = given.canonicalize().ok();
    let start = real.as_deref().unwrap_or(given);
    let mut consulted = Vec::new();
    for dir in start.ancestors() {
        let marker = dir.join(MARKER_FILE);
        consulted.push((marker.clone(), stamp_of(&marker)));
        if let Some(project) = read_marker(&marker, dir) {
            return (project, consulted);
        }
        let git_dir = dir.join(".git");
        consulted.push((git_dir.clone(), stamp_of(&git_dir)));
        if git_dir.exists() {
            return (repository(dir), consulted);
        }
    }
    let project = match real {
        Some(real) => Project { key: format!("cwd:{machine}:{}", real.display()), name: basename(&real) },
        None => Project { key: format!("legacy:{cwd}"), name: basename(given) },
    };
    (project, consulted)
}

fn stamp_of(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok().and_then(|meta| meta.modified().ok())
}

fn read_marker(path: &Path, dir: &Path) -> Option<Project> {
    let table: toml::Table = std::fs::read_to_string(path).ok()?.parse().ok()?;
    let project = table.get("project")?.as_table()?;
    let id = project.get("id")?.as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    let name = project.get("name").and_then(toml::Value::as_str).map(str::trim).filter(|name| !name.is_empty());
    Some(Project { key: format!("marker:{id}"), name: name.map_or_else(|| basename(dir), str::to_string) })
}

/// Key from the oldest root commit, so clones, renames and worktrees keep it. A repository without
/// commits is keyed by its common git directory.
fn repository(root: &Path) -> Project {
    let gitdir = git(root, &["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .map_or_else(|| root.join(".git"), PathBuf::from);
    let key = match git(root, &["rev-list", "--max-parents=0", "HEAD"])
        .and_then(|roots| roots.lines().last().map(str::to_string))
    {
        Some(root_commit) => format!("git:{root_commit}"),
        None => format!("gitdir:{}", gitdir.display()),
    };
    let name = remote_repo_name(root).unwrap_or_else(|| checkout_name(&gitdir));
    Project { key, name }
}

/// `owner/repo` of `origin`, else of the first remote.
fn remote_repo_name(root: &Path) -> Option<String> {
    let remotes = git(root, &["remote"])?;
    let remote = if remotes.lines().any(|name| name == "origin") { "origin" } else { remotes.lines().next()? };
    repo_name_from_url(&git(root, &["remote", "get-url", remote])?)
}

/// Folder name of the main checkout: worktrees keep their repository in the main checkout's `.git`.
fn checkout_name(gitdir: &Path) -> String {
    let checkout =
        if gitdir.file_name().is_some_and(|name| name == ".git") { gitdir.parent().unwrap_or(gitdir) } else { gitdir };
    let name = basename(checkout);
    name.strip_suffix(".git").unwrap_or(&name).to_string()
}

/// `owner/repo` (the last two path segments) from an HTTPS, SSH or scp-like URL, without `.git`.
fn repo_name_from_url(url: &str) -> Option<String> {
    let url = url.trim();
    let path = if let Some((_, rest)) = url.split_once("://") {
        rest.split_once('/').map_or("", |(_, path)| path)
    } else if let Some((host, path)) = url.split_once(':')
        && !host.contains('/')
    {
        path
    } else {
        url
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let segments: Vec<&str> = path.split('/').filter(|segment| !segment.is_empty()).collect();
    match segments.as_slice() {
        [] => None,
        [.., owner, repo] => Some(format!("{owner}/{repo}")),
        [only] => Some((*only).to_string()),
    }
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").arg("-C").arg(dir).args(args).stderr(Stdio::null()).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn basename(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const MACHINE: &str = "machine-1";

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=menvane", "-c", "user.email=menvane@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q"]);
    }

    fn committed_repo(dir: &Path) {
        repo(dir);
        git(dir, &["commit", "-q", "--allow-empty", "-m", "init"]);
    }

    fn marker(dir: &Path, contents: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(".menvane.toml"), contents).unwrap();
    }

    fn resolve_dir(dir: &Path) -> Project {
        resolve(dir.to_str().unwrap(), MACHINE).unwrap()
    }

    fn canonical(path: &Path) -> PathBuf {
        path.canonicalize().unwrap()
    }

    #[test]
    fn marker_beats_enclosing_repo() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main");
        committed_repo(&main);
        let app = main.join("app");
        marker(&app, "[project]\nid = \"app-x\"\nname = \"App X\"\n");
        let deep = app.join("src/deep");
        std::fs::create_dir_all(&deep).unwrap();

        let project = resolve_dir(&deep);
        assert_eq!(project, Project { key: "marker:app-x".into(), name: "App X".into() });
        let docs = main.join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        assert!(resolve_dir(&docs).key.starts_with("git:"), "a directory outside the marker keeps the repo key");
    }

    #[test]
    fn marker_without_project_table_or_id_is_ignored() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main");
        committed_repo(&main);
        let no_table = main.join("no-table");
        marker(&no_table, "id = \"ignored\"\n[other]\nid = \"ignored\"\n");
        let no_id = main.join("no-id");
        marker(&no_id, "[project]\nname = \"no id\"\n");
        let repo_key = resolve_dir(&main).key;
        assert!(repo_key.starts_with("git:"));
        assert_eq!(resolve_dir(&no_table).key, repo_key);
        assert_eq!(resolve_dir(&no_id).key, repo_key);

        let plain = temp.path().join("plain");
        marker(&plain, "[project]\nname = \"no id\"\n");
        assert_eq!(resolve_dir(&plain).key, format!("cwd:{MACHINE}:{}", canonical(&plain).display()));
    }

    #[test]
    fn marker_name_falls_back_to_folder_name() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("notes-folder");
        marker(&folder, "[project]\nid = \"notes\"\n");
        assert_eq!(resolve_dir(&folder), Project { key: "marker:notes".into(), name: "notes-folder".into() });
    }

    #[test]
    fn git_name_comes_from_origin_in_https_ssh_and_scp_forms() {
        let temp = tempfile::tempdir().unwrap();
        let cases = [
            ("https", "https://github.com/acme/widgets.git", "acme/widgets"),
            ("ssh", "ssh://git@example.com:2222/team/tool.git", "team/tool"),
            ("scp", "git@example.org:group/lib.git", "group/lib"),
        ];
        for (folder, url, expected) in cases {
            let dir = temp.path().join(folder);
            committed_repo(&dir);
            git(&dir, &["remote", "add", "origin", url]);
            assert_eq!(resolve_dir(&dir).name, expected, "{url}");
        }
    }

    #[test]
    fn git_name_falls_back_to_first_remote_then_folder() {
        let temp = tempfile::tempdir().unwrap();
        let upstream = temp.path().join("upstream-only");
        committed_repo(&upstream);
        git(&upstream, &["remote", "add", "upstream", "https://example.com/team/shared.git"]);
        assert_eq!(resolve_dir(&upstream).name, "team/shared");

        let plain = temp.path().join("plain-checkout");
        committed_repo(&plain);
        assert_eq!(resolve_dir(&plain).name, "plain-checkout");
    }

    #[test]
    fn worktree_and_main_checkout_share_the_key() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main");
        committed_repo(&main);
        let worktree = temp.path().join("worktree");
        git(&main, &["worktree", "add", "-q", "-b", "feature", worktree.to_str().unwrap()]);
        let sub = main.join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        let main_project = resolve_dir(&main);
        assert!(main_project.key.starts_with("git:"));
        assert_eq!(resolve_dir(&worktree), main_project);
        assert_eq!(resolve_dir(&sub), main_project);
    }

    #[test]
    fn renamed_clone_keeps_the_key() {
        let temp = tempfile::tempdir().unwrap();
        let original = temp.path().join("original");
        committed_repo(&original);
        let renamed = temp.path().join("renamed");
        let status =
            std::process::Command::new("git").args(["clone", "-q"]).arg(&original).arg(&renamed).status().unwrap();
        assert!(status.success());

        assert_eq!(resolve_dir(&renamed).key, resolve_dir(&original).key);
    }

    #[test]
    fn repo_without_commits_uses_gitdir_key() {
        let temp = tempfile::tempdir().unwrap();
        let empty = temp.path().join("empty");
        repo(&empty);
        let project = resolve_dir(&empty);
        assert_eq!(project.key, format!("gitdir:{}", canonical(&empty.join(".git")).display()));
        assert_eq!(project.name, "empty");
    }

    #[test]
    fn directory_outside_git_is_keyed_by_machine_and_path() {
        let temp = tempfile::tempdir().unwrap();
        let plain = temp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let project = resolve_dir(&plain);
        assert_eq!(project.key, format!("cwd:{MACHINE}:{}", canonical(&plain).display()));
        assert_eq!(project.name, "plain");
    }

    #[test]
    fn adding_marker_or_git_init_changes_cached_answer() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("parent");
        let sub = parent.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        assert!(resolve_dir(&sub).key.starts_with("cwd:"));

        marker(&parent, "[project]\nid = \"late\"\n");
        assert_eq!(resolve_dir(&sub).key, "marker:late");

        let other = temp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        assert!(resolve_dir(&other).key.starts_with("cwd:"));
        git(&other, &["init", "-q"]);
        assert!(resolve_dir(&other).key.starts_with("gitdir:"));
        git(&other, &["commit", "-q", "--allow-empty", "-m", "init"]);
        assert!(resolve_dir(&other).key.starts_with("git:"));
    }

    #[test]
    fn missing_directory_outside_a_repo_is_legacy() {
        let project = resolve("/nonexistent/menvane-identity/old-project", MACHINE).unwrap();
        assert_eq!(
            project,
            Project { key: "legacy:/nonexistent/menvane-identity/old-project".into(), name: "old-project".into() }
        );
    }

    #[test]
    fn empty_cwd_has_no_project() {
        assert_eq!(resolve("", MACHINE), None);
    }
}
