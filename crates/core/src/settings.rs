//! What survives a restart, stored as JSON in Application Support: the projects on
//! the rail and the agents that can be started. No credentials live here; each
//! agent uses whatever sign-in its own CLI already holds.
pub use crate::agent::AgentSpec;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

/// What sending another message does while the agent is still working.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FollowUpMode {
    /// Hold the message until the current turn finishes.
    Queue,
    /// Deliver the message to the running turn immediately.
    #[default]
    Steer,
}

/// What orders the thread list, newest first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadSort {
    /// The latest message sent or turn finished.
    #[default]
    LastActive,
    /// The first message sent.
    Created,
}

/// How a turn's thinking and tool calls show in the transcript.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActivityMode {
    /// Never shown; edits that open a diff still are.
    Hidden,
    /// Shown while the turn runs, then folded into one line at its end.
    #[default]
    Summary,
    /// Always shown in place.
    Visible,
}

/// When a file being edited is written back to disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveMode {
    /// When the editor loses focus: another pane, tab or window.
    #[default]
    FocusChange,
    /// A moment after typing stops.
    AfterDelay,
    /// Only with ⌘ S.
    Manual,
}
impl SaveMode {
    pub const ALL: [SaveMode; 3] = [Self::FocusChange, Self::AfterDelay, Self::Manual];
    pub fn name(self) -> &'static str {
        match self {
            Self::FocusChange => "On focus change",
            Self::AfterDelay => "After a delay",
            Self::Manual => crate::text!("Only with {}", keys("secondary-s")),
        }
    }
}

/// Whether a push that lands throws confetti, and where.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confetti {
    /// A burst from the push button.
    #[default]
    Button,
    /// A shower across the whole window.
    Window,
    Off,
}

/// A project on the rail: its main folder (where agents run and threads are
/// filed), the name it goes by, and any further folders it spans.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "SavedEntry")]
pub struct ProjectEntry {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<PathBuf>,
    /// What its threads and picks are filed under, for a project whose main
    /// folder is another's too. Without one, that's the main folder's path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// A picture it goes by on the rail in place of its initials: one of its
    /// own files, mostly, such as its favicon or app icon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<PathBuf>,
}

/// Earlier settings listed projects as bare paths.
#[derive(Deserialize)]
#[serde(untagged)]
enum SavedEntry {
    Path(PathBuf),
    Full {
        path: PathBuf,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        folders: Vec<PathBuf>,
        #[serde(default)]
        key: Option<String>,
        #[serde(default)]
        icon: Option<PathBuf>,
    },
}
impl From<SavedEntry> for ProjectEntry {
    fn from(saved: SavedEntry) -> Self {
        match saved {
            SavedEntry::Path(path) => Self { path, name: None, folders: Vec::new(), key: None, icon: None },
            SavedEntry::Full { path, name, folders, key, icon } => Self { path, name, folders, key, icon },
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub projects: Vec<ProjectEntry>,
    /// Any command that speaks ACP on stdio can be listed here.
    pub agents: Vec<AgentSpec>,
    /// The agents Chat ships that were already added to `agents`, so one
    /// shipped later is added once and one taken out stays out.
    pub shipped_agents: Vec<String>,
    /// The agent new threads start with in projects that never picked one:
    /// the last one picked anywhere.
    pub agent: usize,
    /// Interface and code fonts by family name; unset means the default.
    pub ui_font: Option<String>,
    pub mono_font: Option<String>,
    /// Base sizes for interface copy and monospace content; unset means the default.
    pub ui_font_size: Option<f32>,
    pub mono_font_size: Option<f32>,
    /// The code font's weight, 100 to 900; unset means regular (400).
    pub mono_font_weight: Option<u16>,
    /// The font and size of open files and diffs; unset follows the code font.
    pub editor_font: Option<String>,
    pub editor_font_size: Option<f32>,
    /// The font and size of terminals; unset follows the code font.
    pub terminal_font: Option<String>,
    pub terminal_font_size: Option<f32>,
    /// How messages sent during a running turn are delivered.
    pub follow_up_mode: FollowUpMode,
    /// How thinking and tool calls show in the transcript.
    pub activity: ActivityMode,
    /// What orders the thread list.
    pub thread_sort: ThreadSort,
    /// Whether threads that finish or need an answer out of sight post a
    /// system notification; unset means they do.
    pub notifications: Option<bool>,
    /// Columns per tab stop in code views; unset means the default (4).
    pub tab_width: Option<usize>,
    /// Whether code views draw indent guides; unset means they do.
    pub indent_guides: Option<bool>,
    /// Whether editors wrap long lines to their width.
    pub word_wrap: bool,
    /// When edited files are saved.
    pub save_mode: SaveMode,
    /// How long typing pauses before an edit is saved, with `AfterDelay`.
    pub save_delay_ms: Option<u64>,
    /// The commit box's height, once dragged; unset means it grows with its text.
    pub commit_box_height: Option<f32>,
    /// The groups column's width in Divide & commit, once dragged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub divide_groups_width: Option<f32>,
    /// The branch each project's stacks go into, once picked; by its main
    /// checkout. Unset means the repository's default branch.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stack_bases: BTreeMap<PathBuf, String>,
    /// A stack's pull requests open ready for review rather than as drafts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stack_ready: bool,
    /// How stacks were last merged: `--squash` or `--rebase`; unset means with merge commits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_merge: Option<String>,
    /// Whether missions (tiny games from the status bar) are offered; unset means they are.
    pub missions: Option<bool>,
    /// Whether a push that lands throws confetti, and where.
    pub confetti: Confetti,
    /// Whether an image's change shows before above after rather than beside it.
    pub image_diff_stacked: bool,
    /// Language servers beside or instead of the defaults, matched by name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub language_servers: Vec<crate::lsp::ServerSpec>,
    /// The model and effort last picked in each project, by agent name, that
    /// new threads there start on. Chats are under the empty path.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub project_picks: BTreeMap<PathBuf, BTreeMap<String, Picks>>,
    /// The agent last picked in each project, by name, that new threads there
    /// start with. Chats are under the empty path.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub project_agents: BTreeMap<PathBuf, String>,
    /// What an agent that saves a pick as its own default (Codex does) started
    /// on before any pick, by agent name, so projects with no picks keep it.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub base_picks: BTreeMap<String, Picks>,
    /// Where the window was left, to open there again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<LastPlace>,
    /// `%` messages make their branch in a new worktree, with a thread of
    /// its own, rather than in the folder on show.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub branch_as_worktree: bool,
    /// `%` messages make their branch in the folder on show but go to a new
    /// thread there, leaving the thread they were typed in as it was.
    /// `branch_as_worktree` wins when both are set.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub branch_in_new_thread: bool,
    /// A file of rules the commit message writer follows, such as a shared
    /// AGENTS.md; without one, Chat's own `commit-instructions.md` if written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_instructions: Option<PathBuf>,
    /// The model and effort the commit message writer runs on, by agent name;
    /// an agent missing here writes on its own defaults.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub commit_picks: BTreeMap<String, Picks>,
    /// Notes jotted in the thread list to prompt later, newest first, by
    /// project key (empty for Chats).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub notes: BTreeMap<String, Vec<Note>>,
    /// The tabs open beside each project's chat, by what its threads are
    /// filed under, to open again on the next launch.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub project_tabs: BTreeMap<String, SavedTabs>,
}

/// A project's tabs, in order. A launch opens on the chat, whichever was showing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedTabs {
    pub tabs: Vec<SavedTab>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTab {
    pub kind: SavedTabKind,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
}

/// The tabs that can be opened again from nothing but their paths. The rest
/// (pages, commits' changes, logs, subagents) hold what a restart doesn't keep.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedTabKind {
    Chat,
    File(PathBuf),
    /// A file's change from the Git panel, staged or not.
    GitDiff(PathBuf, bool),
    /// A shell in this folder: a new one, since the old one ended with the app.
    Terminal(PathBuf),
    /// A repository's commit graph, by its root.
    Commits(PathBuf),
}

/// An idea or fix noted to prompt later, and when it was noted.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Note {
    pub text: String,
    pub at: i64,
}

/// Where things were left: the project on show, each project's thread and
/// tabs, and the panels.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LastPlace {
    /// The project on show, by its key; empty for Chats.
    pub project: String,
    /// The right panel's page: Context, Changes or Files.
    pub side: String,
    pub side_open: bool,
    pub threads_open: bool,
    /// By project key.
    pub views: BTreeMap<String, LastView>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LastView {
    /// The thread on show, by its id in the store.
    pub thread: Option<i64>,
    /// Tabs beside the chat, which is always first and isn't listed.
    pub tabs: Vec<LastTab>,
    /// The tab on show; 0 is the chat.
    pub active: usize,
}

/// A tab worth opening again. Browsers, logs and Git output aren't kept.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LastTab {
    File { path: PathBuf },
    Diff { path: PathBuf },
    GitDiff { path: PathBuf, staged: bool },
    Terminal { cwd: PathBuf },
    Commits { root: PathBuf },
    Divide { root: PathBuf },
    TurnDiff { root: PathBuf, start: String, end: String, path: Option<PathBuf> },
    Plan,
}

/// Setting choices as (id, value).
pub type Picks = Vec<(String, String)>;

/// The commit box can't be dragged shorter than this.
pub const COMMIT_BOX_MIN: f32 = 96.;
/// The narrowest the Divide & commit groups column goes, and its width until dragged.
pub const DIVIDE_GROUPS_MIN: f32 = 220.;
pub const DIVIDE_GROUPS_WIDTH: f32 = 320.;

/// Where settings live; `CHAT_CONFIG_DIR` overrides it, for trying things out.
pub fn dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CHAT_CONFIG_DIR") {
        return Some(dir.into());
    }
    if cfg!(windows) {
        // %APPDATA%, the roaming profile: where Windows apps keep settings.
        return Some(PathBuf::from(std::env::var_os("APPDATA")?).join("Chat"));
    }
    let home = crate::paths::home()?;
    Some(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Chat")
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config")).join("chat")
    })
}

impl Settings {
    /// The file the commit message writer takes its rules from: the one
    /// picked, else Chat's own in the settings folder.
    pub fn commit_instructions_path(&self) -> Option<PathBuf> {
        self.commit_instructions.clone().or_else(|| dir().map(|d| d.join("commit-instructions.md")))
    }

    /// The rules in that file, when it has any.
    pub fn commit_instructions_text(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.commit_instructions_path()?).ok()?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    }

    pub fn load() -> Self {
        let mut settings = dir()
            .and_then(|d| std::fs::read(d.join("settings.json")).ok())
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .unwrap_or_default();
        settings.add_shipped_agents();
        if settings.agents.is_empty() {
            settings.agents = AgentSpec::defaults();
        }
        settings.agent = settings.agent.min(settings.agents.len() - 1);
        settings.ui_font_size = settings.ui_font_size.filter(|size| size.is_finite() && (11.0..=16.0).contains(size));
        settings.mono_font_size = settings.mono_font_size.filter(|size| size.is_finite() && (10.0..=16.0).contains(size));
        settings.editor_font_size = settings.editor_font_size.filter(|size| size.is_finite() && (10.0..=16.0).contains(size));
        settings.terminal_font_size = settings.terminal_font_size.filter(|size| size.is_finite() && (10.0..=18.0).contains(size));
        settings.mono_font_weight = settings.mono_font_weight.filter(|w| (100..=900).contains(w) && w % 100 == 0);
        settings.tab_width = settings.tab_width.filter(|width| (1..=8).contains(width));
        settings.commit_box_height = settings.commit_box_height.filter(|h| h.is_finite() && *h >= COMMIT_BOX_MIN);
        settings.divide_groups_width = settings.divide_groups_width.filter(|w| w.is_finite() && *w >= DIVIDE_GROUPS_MIN);
        settings
    }
    fn add_shipped_agents(&mut self) {
        // Settings from before this list had the first two shipped agents.
        if self.shipped_agents.is_empty() && !self.agents.is_empty() {
            self.shipped_agents = vec!["Claude Code".into(), "Codex".into()];
        }
        for spec in AgentSpec::defaults() {
            if self.shipped_agents.contains(&spec.name) {
                continue;
            }
            self.shipped_agents.push(spec.name.clone());
            if !self.agents.iter().any(|a| a.name == spec.name) {
                self.agents.push(spec);
            }
        }
    }
    pub fn save(&self) -> anyhow::Result<()> {
        let dir = dir().ok_or_else(|| anyhow::anyhow!("no home directory"))?;
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("settings.json"), serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
    /// Where threads that belong to no project run.
    pub fn scratch() -> PathBuf {
        let dir = dir().unwrap_or_else(std::env::temp_dir).join("scratch");
        let _ = std::fs::create_dir_all(&dir);
        dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shipped_agent_is_added_once_and_stays_out_once_removed() {
        let mut fresh = Settings::default();
        fresh.add_shipped_agents();
        assert_eq!(fresh.agents, AgentSpec::defaults());

        let mut old: Settings = serde_json::from_str(r#"{"agents": [{"name": "Codex", "command": "npx"}]}"#).unwrap();
        old.add_shipped_agents();
        let names: Vec<_> = old.agents.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Codex", "OpenCode"], "Claude Code was taken out before; OpenCode is new");

        old.agents.pop();
        old.add_shipped_agents();
        assert_eq!(old.agents.len(), 1, "OpenCode, taken out, stays out");
    }

    #[test]
    fn old_settings_default_to_steer_mode() {
        let settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.follow_up_mode, FollowUpMode::Steer);
    }

    #[test]
    fn activity_defaults_to_summary_and_round_trips() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.activity, ActivityMode::Summary);
        let settings = Settings { activity: ActivityMode::Hidden, ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.activity, ActivityMode::Hidden);
    }

    #[test]
    fn projects_read_bare_paths_and_full_entries() {
        let settings: Settings =
            serde_json::from_str(r#"{"projects": ["/a", {"path": "/b", "name": "Bee", "folders": ["/c"]}]}"#).unwrap();
        assert_eq!(settings.projects[0], ProjectEntry { path: "/a".into(), name: None, folders: vec![], key: None, icon: None });
        assert_eq!(settings.projects[1].name.as_deref(), Some("Bee"));
        assert_eq!(settings.projects[1].folders, [PathBuf::from("/c")]);
        let again: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(again.projects, settings.projects);
    }

    #[test]
    fn follow_up_mode_round_trips() {
        let settings = Settings { follow_up_mode: FollowUpMode::Queue, ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.follow_up_mode, FollowUpMode::Queue);
    }

    #[test]
    fn typography_sizes_are_optional_and_round_trip() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.ui_font_size, None);
        assert_eq!(old.mono_font_size, None);

        let settings = Settings { ui_font_size: Some(15.), mono_font_size: Some(14.), ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.ui_font_size, Some(15.));
        assert_eq!(restored.mono_font_size, Some(14.));
    }

    #[test]
    fn indentation_is_optional_and_round_trips() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.tab_width, None);
        assert_eq!(old.indent_guides, None);

        let settings = Settings { tab_width: Some(2), indent_guides: Some(false), ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.tab_width, Some(2));
        assert_eq!(restored.indent_guides, Some(false));
    }
}
