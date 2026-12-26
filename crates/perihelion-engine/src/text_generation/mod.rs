//! Titles, branch names, commit messages and pull request text written by a
//! model, as T3 Code writes them (MIT). Only an agent the user chats with, or
//! an API they added, is ever asked, and nothing waits on the answer: a
//! caller that gets none keeps its plain text.
//!
//! Every method blocks, and stops when [`perihelion_git::cancellable`] says so.
//! Claude Code and Codex are run with tools, hooks, MCP servers and saved
//! sessions off (for Codex that takes its own model list with the tools cut
//! out, and an answer from a run that used one is dropped); the other agents
//! cannot be, so they are never run for this.

pub(crate) mod guide;
mod prompts;
pub(crate) mod run;
pub(crate) use run::{brief, quoted, run};
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use perihelion_core::{Thread, ThreadId, ThreadStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::EnvVar;
use crate::engine::{AgentChoice, Engine};
use crate::error::{Error, Result};
use crate::secrets::VarKind;
use crate::settings::AppSettings;

use prompts::Prompt;

/// The folder in the data folder that runs work in.
const RUNS: &str = "text-generation";

/// Removes the files of runs a crash cut short.
pub(crate) fn sweep_runs(data_dir: &Path) {
    run::sweep(&data_dir.join(RUNS));
}

/// How long a text the user asked for may take.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(180);
/// How long it may take where plain text stands in for it.
pub const FALLBACK_TIMEOUT: Duration = Duration::from_secs(60);
const CANCELLED: &str = "Cancelled.";
const NO_WRITER: &str = "No text generation model is available. Choose one in Settings.";
/// Bytes of an `AGENTS.md` or `CLAUDE.md` that are quoted.
const INSTRUCTIONS_BYTES: u64 = 20_000;

/// Which model writes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TextModel {
    /// The chat's own agent, on its small model.
    #[default]
    Chat,
    /// Nothing is generated.
    Off,
    /// One agent choice; an empty model is the agent's small one.
    Agent { agent: String, model: String },
    /// A model of an added text generator.
    Generator { id: String, model: String },
}

/// How a new worktree's branch is named from the first message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BranchNaming {
    /// The prefix, a slash and a short name.
    #[default]
    Static,
    /// A prefix the model picks, such as `feat/` or `fix/`.
    Semantic,
    /// Whatever the user's instructions say.
    Custom,
}

/// How commit messages and pull requests are written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WritingStyle {
    #[default]
    RepoConventions,
    ConventionalCommits,
    Custom,
}

/// The "written text" settings. Thread title instructions are
/// [`AppSettings::custom_title_instructions`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextGenerationSettings {
    /// For titles and other text.
    pub model: TextModel,
    /// For commit messages, pull requests and branch names; `None` uses
    /// [`Self::model`].
    pub source_control_model: Option<TextModel>,
    pub branch_naming: BranchNaming,
    pub branch_prefix: String,
    pub branch_instructions: String,
    pub style: WritingStyle,
    pub custom_instructions: String,
    pub follow_pr_templates: bool,
}

impl Default for TextGenerationSettings {
    fn default() -> Self {
        Self {
            model: TextModel::Chat,
            source_control_model: None,
            branch_naming: BranchNaming::Static,
            branch_prefix: "perihelion".to_owned(),
            branch_instructions: String::new(),
            style: WritingStyle::RepoConventions,
            custom_instructions: String::new(),
            follow_pr_templates: true,
        }
    }
}

impl TextGenerationSettings {
    pub fn source_control(&self) -> &TextModel {
        self.source_control_model.as_ref().unwrap_or(&self.model)
    }
}

/// The service behind a text generator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GeneratorKind {
    OpenAi,
    Anthropic,
    OpenRouter,
    /// Any OpenAI-compatible API at its own base URL.
    Custom,
}

impl GeneratorKind {
    pub const ALL: [Self; 4] = [
        Self::OpenAi,
        Self::Anthropic,
        Self::OpenRouter,
        Self::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::OpenRouter => "OpenRouter",
            Self::Custom => "Custom (OpenAI-compatible)",
        }
    }

    /// Fixed for the named services; empty for [`Self::Custom`].
    pub fn base_url(self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1",
            Self::Anthropic => "https://api.anthropic.com/v1",
            Self::OpenRouter => "https://openrouter.ai/api/v1",
            Self::Custom => "",
        }
    }
}

/// A model API the user added. Its key stays in the secret store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextGenerator {
    pub id: String,
    pub kind: GeneratorKind,
    pub label: String,
    pub base_url: String,
    pub enabled: bool,
    /// The key's row, or none for a custom API without one.
    #[serde(default)]
    pub key: Vec<EnvVar>,
    /// The models it listed last.
    #[serde(default)]
    pub models: Vec<String>,
}

/// The small model a provider writes short text with, `None` for providers
/// that cannot be run for this.
fn small_model(provider: &str) -> Option<&'static str> {
    match provider {
        "claude-code" => Some("claude-haiku-5-5"),
        "codex" => Some("gpt-6-luna"),
        _ => None,
    }
}

enum Writer {
    Agent(Box<AgentChoice>, String),
    Api(TextGenerator, String),
}

impl Writer {
    /// What a later read of the settings must still name. The account counts:
    /// an agent's id can pass to another account when one is removed.
    fn identity(&self) -> (&str, Option<&str>, &str) {
        match self {
            Self::Agent(a, model) => (&a.id, a.account_id(), model),
            Self::Api(g, model) => (&g.id, None, model),
        }
    }
}

/// What text is wanted for, so who may write it can be asked again.
#[derive(Clone, Copy)]
struct Purpose<'a> {
    source_control: bool,
    /// Tidying a dictated transcript, which may have a model of its own.
    cleanup: bool,
    thread: Option<&'a ThreadId>,
}

fn scope(id: &str) -> String {
    format!("textgen/{id}")
}

/// Seen by [`Engine::agents_busy`] while it lives.
struct Writing<'a>(&'a AtomicUsize);

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Engine {
    fn writing_now(&self) -> Writing<'_> {
        self.inner.writing.fetch_add(1, Ordering::SeqCst);
        Writing(&self.inner.writing)
    }

    /// Lets the installed agent CLIs write text. Only the app does this, so no
    /// test or helper process ever runs a signed-in agent by accident.
    pub fn use_agent_writers(&self) {
        self.inner.agent_writers.store(true, Ordering::Relaxed);
    }

    fn writer_cli(&self, provider: &str) -> Option<PathBuf> {
        if !self.policy_allows_provider(provider) {
            return None;
        }
        if !self.inner.agent_writers.load(Ordering::Relaxed) {
            return self
                .inner
                .writer_clis
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(provider)
                .cloned();
        }
        perihelion_acp::resolve_program(match provider {
            "claude-code" => "claude",
            "codex" => "codex",
            _ => return None,
        })
    }

    fn can_write(&self, choice: &AgentChoice) -> bool {
        !choice.offline
            && choice.enabled
            && !choice.needs_account
            && self.writer_cli(&choice.provider).is_some()
    }

    /// The chat's agent as it last ran, and the model it used.
    fn chat_agent(&self, thread: &ThreadId, agents: &[AgentChoice]) -> Option<AgentChoice> {
        let thread = self.thread_of(thread).ok()?;
        let session = self
            .inner
            .store
            .get_session(thread.active_session_id.as_ref()?)
            .ok()??;
        agents
            .iter()
            .find(|a| {
                a.provider == session.provider && a.account_id() == session.account_id.as_deref()
            })
            .map(|a| a.with_model(session.model))
    }

    /// Who may write, from the settings as they are now: the chosen model, or
    /// the chat's agent. Text never goes to anyone else.
    fn writers(&self, purpose: Purpose) -> Result<Vec<Writer>> {
        let settings = self.settings()?;
        let selection = match &settings.voice.cleanup_model {
            Some(model) if purpose.cleanup => model,
            _ if purpose.source_control => settings.text_generation.source_control(),
            _ => &settings.text_generation.model,
        };
        // A provider the project turned off writes nothing for it.
        let off = match purpose.thread {
            Some(id) => self.providers_off(&self.thread_of(id)?.project_id)?,
            None => Vec::new(),
        };
        let usable = || match purpose.thread.and_then(|id| self.thread_of(id).ok()) {
            Some(thread) => self.agents_in(&thread.project_id),
            None => self.workspace_agents(),
        };
        let mut writers = Vec::new();
        match selection {
            TextModel::Off => {}
            TextModel::Agent { agent, model } => {
                let agents = usable();
                if let Some(choice) = agents.iter().find(|a| a.id == *agent)
                    && self.can_write(choice)
                    && !off.contains(&choice.provider)
                {
                    let model = match model.as_str() {
                        "" => small_model(&choice.provider).unwrap_or_default(),
                        model => model,
                    };
                    writers.push(Writer::Agent(Box::new(choice.clone()), model.to_owned()));
                }
            }
            TextModel::Generator { id, model } => {
                if let Some(generator) = settings
                    .text_generators
                    .iter()
                    .find(|g| g.id == *id && g.enabled)
                    && !model.is_empty()
                {
                    writers.push(Writer::Api(generator.clone(), model.clone()));
                }
            }
            TextModel::Chat => {
                let chat = purpose
                    .thread
                    .and_then(|id| self.chat_agent(id, &usable()))
                    .filter(|c| self.can_write(c) && !off.contains(&c.provider));
                if let Some(choice) = chat
                    && let Some(small) = small_model(&choice.provider)
                {
                    writers.push(Writer::Agent(Box::new(choice.clone()), small.to_owned()));
                    // An account may not have the small model; its chat model works.
                    if choice.model != small && choice.model != "default" {
                        let model = choice.model.clone();
                        writers.push(Writer::Agent(Box::new(choice), model));
                    }
                }
            }
        }
        Ok(writers)
    }

    fn ask(&self, writer: &Writer, prompt: &Prompt, timeout: Duration) -> Result<Value> {
        let root = self.inner.data_dir.join(RUNS);
        let answer = match writer {
            Writer::Agent(choice, model) => {
                self.ensure_current_account(choice)?;
                let _profile_use = self.use_agent_profile(choice)?;
                let mut launch = self.validated_account_launch(choice)?;
                self.apply_provider_env(choice, &mut launch)?;
                let cli = self
                    .writer_cli(&choice.provider)
                    .ok_or_else(|| Error::Invalid(NO_WRITER.to_owned()))?;
                let run = match choice.provider.as_str() {
                    "codex" => run::codex,
                    _ => run::claude,
                };
                run(&cli, &launch, &root, model, prompt, timeout)
            }
            Writer::Api(generator, model) => {
                let key = self.generator_key(generator)?;
                let api = run::Api {
                    kind: generator.kind,
                    base_url: &generator.base_url,
                    key: &key,
                    label: &generator.label,
                };
                api.generate(&root, model, &prompt.text, timeout)
                    .and_then(|text| {
                        prompts::answer(&text, prompt.fields).ok_or_else(|| {
                            format!("{} returned invalid structured output.", generator.label)
                        })
                    })
            }
        };
        answer.map_err(Error::Invalid)
    }

    /// The first answer of those who may write; `None` when there is nobody,
    /// or the settings stopped naming one while it ran.
    fn write(&self, purpose: Purpose, prompt: &Prompt, timeout: Duration) -> Result<Option<Value>> {
        let allowed = |writer: &Writer| -> Result<bool> {
            let now = self.writers(purpose)?;
            Ok(now.iter().any(|w| w.identity() == writer.identity()))
        };
        let _writing = self.writing_now();
        let ends = Instant::now() + timeout;
        let mut failed = None;
        for writer in self.writers(purpose)? {
            if !allowed(&writer)? {
                return Ok(None);
            }
            // The time is for all of them together.
            let left = ends.saturating_duration_since(Instant::now());
            if failed.is_some() && left.is_zero() {
                break;
            }
            match self.ask(&writer, prompt, left) {
                Ok(value) => return Ok(allowed(&writer)?.then_some(value)),
                Err(error) => {
                    let stop = error.to_string().ends_with(CANCELLED);
                    failed = Some(error);
                    if stop {
                        break;
                    }
                }
            }
        }
        match failed {
            Some(error) => Err(error),
            None => Ok(None),
        }
    }

    /// A dictated transcript as the model that writes text tidied it.
    pub(crate) fn rewrite_transcript(
        &self,
        thread: Option<&ThreadId>,
        prompt: String,
    ) -> Result<Option<String>> {
        let prompt = Prompt {
            text: prompt,
            fields: &[("transcription", "string")],
        };
        let purpose = Purpose {
            source_control: false,
            cleanup: true,
            thread,
        };
        Ok(self
            .write(purpose, &prompt, FALLBACK_TIMEOUT)?
            .and_then(|v| v["transcription"].as_str().map(|t| t.trim().to_owned()))
            .filter(|t| !t.is_empty()))
    }

    fn title_from_model(
        &self,
        thread_id: &ThreadId,
        message: &str,
        previous: Option<&str>,
    ) -> Result<Option<String>> {
        let settings = self.settings()?;
        let project = self.project_of(&self.thread_of(thread_id)?.project_id)?;
        let prompt = prompts::title(
            message,
            &project.name,
            previous,
            &settings.custom_title_instructions,
        );
        let purpose = Purpose {
            source_control: false,
            cleanup: false,
            thread: Some(thread_id),
        };
        Ok(self
            .write(purpose, &prompt, WRITE_TIMEOUT)?
            .and_then(|v| v["title"].as_str().and_then(prompts::clean_title)))
    }

    /// A title for a chat's first `message`; `None` when nothing writes one.
    pub fn write_title(&self, thread_id: &ThreadId, message: &str) -> Result<Option<String>> {
        let purpose = Purpose {
            source_control: false,
            cleanup: false,
            thread: Some(thread_id),
        };
        if self.writers(purpose)?.is_empty() {
            return Ok(None);
        }
        self.title_from_model(thread_id, message, None)
    }

    /// A new title from the whole chat, with the one it replaces; `None` when
    /// the old one still fits.
    pub fn regenerate_title(&self, thread_id: &ThreadId) -> Result<Option<(String, String)>> {
        let settings = self.settings()?;
        if settings.text_generation.model == TextModel::Off {
            return Err(Error::Invalid(
                "Text generation is off. Turn it on in Settings.".to_owned(),
            ));
        }
        let previous = self.thread_of(thread_id)?.title;
        let context = prompts::title_context(&self.inner.store.list_items(thread_id)?);
        if context.is_empty() {
            return Err(Error::Invalid(
                "This chat has no messages to title yet.".to_owned(),
            ));
        }
        let purpose = Purpose {
            source_control: false,
            cleanup: false,
            thread: Some(thread_id),
        };
        if self.writers(purpose)?.is_empty() {
            return Err(Error::Invalid(NO_WRITER.to_owned()));
        }
        let title = self.title_from_model(thread_id, &context, Some(&previous))?;
        Ok(title
            .filter(|title| *title != previous)
            .map(|title| (previous, title)))
    }

    /// Names the chat `title` only while it is still called `expected`, so a
    /// title that arrives after a rename or for a deleted chat is dropped.
    pub fn replace_title(&self, thread_id: &ThreadId, expected: &str, title: &str) -> Result<bool> {
        Ok(self
            .inner
            .store
            .replace_thread_title(thread_id, expected, title)?)
    }

    /// The chat and its placeholder branch, while a rename harms nobody: no
    /// other chat uses it, it was never pushed and it is not being shipped.
    fn placeholder_branch(&self, thread_id: &ThreadId) -> Result<Option<(Thread, String)>> {
        let thread = self.thread_of(thread_id)?;
        let (Some(branch), Some(worktree)) = (&thread.branch, &thread.worktree_path) else {
            return Ok(None);
        };
        // Also the `-2` of a second worktree. Never in the user's own.
        if !branch.starts_with("perihelion/new-chat-")
            || !crate::workspace_choice::ends_like(branch, thread_id)
            || !self.is_made_worktree(Path::new(worktree))
        {
            return Ok(None);
        }
        let shared = self
            .inner
            .store
            .list_threads(&thread.project_id)?
            .iter()
            .any(|other| {
                other.id != thread.id
                    && other.status != ThreadStatus::Archived
                    && (other.branch.as_ref() == Some(branch)
                        || other.worktree_path.as_ref() == Some(worktree))
            });
        if shared
            || self.shipping(thread_id)?
            || !perihelion_git::unpushed(Path::new(worktree), branch)?
        {
            return Ok(None);
        }
        let branch = branch.clone();
        Ok(Some((thread, branch)))
    }

    /// Writes a name after the first `message` for the branch of a chat's new
    /// worktree. [`Self::rename_branch`] gives it.
    pub fn write_branch(
        &self,
        thread_id: &ThreadId,
        message: &str,
    ) -> Result<Option<WrittenBranch>> {
        let settings = self.settings()?;
        let Some((thread, _)) = self.placeholder_branch(thread_id)? else {
            return Ok(None);
        };
        let text = &settings.text_generation;
        let purpose = Purpose {
            source_control: true,
            cleanup: false,
            thread: Some(thread_id),
        };
        if self.writers(purpose)?.is_empty() {
            return Ok(None);
        }
        let prompt = prompts::branch(message, text.branch_naming, &text.branch_instructions);
        let Some(name) = self.write(purpose, &prompt, WRITE_TIMEOUT)?.and_then(|v| {
            prompts::clean_branch(
                v["branch"].as_str()?,
                text.branch_naming,
                &text.branch_prefix,
            )
        }) else {
            return Ok(None);
        };
        let mut folders: Vec<_> = thread.worktree_path.iter().map(PathBuf::from).collect();
        folders.extend(
            self.thread_repos(&thread)?
                .into_iter()
                .map(|repo| repo.path),
        );
        Ok(Some(WrittenBranch { name, folders }))
    }

    /// Renames the placeholder branch of a chat's new worktree. No git step
    /// may run in its folders meanwhile. Returns the name it got.
    pub fn rename_branch(
        &self,
        thread_id: &ThreadId,
        written: &WrittenBranch,
    ) -> Result<Option<String>> {
        let Some((thread, branch)) = self.placeholder_branch(thread_id)? else {
            return Ok(None);
        };
        let (branch, dir) = (&branch, thread.worktree_path.as_deref().unwrap_or_default());
        let renamed =
            perihelion_git::rename_unpushed_branch(Path::new(dir), branch, &written.name)?;
        let Some(name) = renamed else {
            return Ok(None);
        };
        for repo in self.thread_repos(&thread)? {
            if let Err(error) = perihelion_git::rename_unpushed_branch(&repo.path, branch, &name) {
                log::warn!("couldn't rename the branch of {}: {error}", repo.name);
            }
        }
        self.inner.store.set_thread_branch(thread_id, &name)?;
        Ok(Some(name))
    }

    /// The instructions for commits and for pull requests, whether they are
    /// Conventional Commits, and whether they are the user's own text.
    fn writing_style(
        settings: &TextGenerationSettings,
        dir: &Path,
        claude: bool,
    ) -> (String, String, bool, bool) {
        match settings.style {
            WritingStyle::ConventionalCommits => (
                "Use Conventional Commits when generating commit subjects. Prefer the narrowest accurate type and include a scope only when it is obvious from the diff. Start the description after the colon with a lowercase word, never a proper noun or acronym, because commitlint rejects a capitalized description.".to_owned(),
                "Keep the change request title concise. When the listed commits use Conventional Commits, write the title as a Conventional Commit subject too, for example 'feat(web): add a recorder', with the narrowest accurate type, a scope only when obvious, and a lowercase description. Otherwise do not force Conventional Commit syntax into the title.".to_owned(),
                true,
                false,
            ),
            WritingStyle::Custom => {
                let own = settings.custom_instructions.clone();
                (own.clone(), own, false, true)
            }
            WritingStyle::RepoConventions => {
                let mut examples = Vec::new();
                let subjects = perihelion_git::recent_commit_subjects(dir).unwrap_or_default();
                if !subjects.is_empty() {
                    examples.push(format!(
                        "Recent commit subjects from this repository:\n{}",
                        subjects.join("\n")
                    ));
                }
                let agents = repository_file(dir, "AGENTS.md");
                if !agents.is_empty() {
                    examples.push(format!("Local AGENTS.md:\n{agents}"));
                }
                let claude = if claude {
                    repository_file(dir, "CLAUDE.md")
                } else {
                    String::new()
                };
                // Often a link to or copy of AGENTS.md.
                if !claude.is_empty() && claude != agents {
                    examples.push(format!("Local CLAUDE.md:\n{claude}"));
                }
                let examples: String = examples.iter().map(|e| format!("\n\n{e}")).collect();
                (
                    format!("Follow the repository's established commit message style when examples are available.{examples}"),
                    format!("Follow the repository's established change request title and body style when examples are available.{examples}"),
                    false,
                    false,
                )
            }
        }
    }

    /// A commit message for what `dir` would commit: what is staged, or with
    /// `staged_only` off every change. `None` when nothing writes one or there
    /// is nothing to commit.
    pub fn write_commit_message(
        &self,
        thread: Option<&ThreadId>,
        dir: &Path,
        staged_only: bool,
        timeout: Duration,
    ) -> Result<Option<String>> {
        let purpose = Purpose {
            source_control: true,
            cleanup: false,
            thread,
        };
        let writers = self.writers(purpose)?;
        if writers.is_empty() {
            return Ok(None);
        }
        let settings = self.settings()?;
        let Some(changes) = perihelion_git::commit_context(dir, staged_only)? else {
            return Ok(None);
        };
        let (own, _, conventional, _) =
            Self::writing_style(&settings.text_generation, dir, is_claude(&writers));
        let branch = perihelion_git::Repo::discover(dir)?.current_branch()?;
        let prompt = prompts::commit(branch.as_deref(), &changes, &own);
        Ok(self.write(purpose, &prompt, timeout)?.map(|v| {
            prompts::clean_commit(
                v["subject"].as_str().unwrap_or_default(),
                v["body"].as_str().unwrap_or_default(),
                conventional,
            )
        }))
    }

    /// Blocking: the message for a commit nobody typed one for. The chat's
    /// title when none can be written, as for a published branch.
    pub fn commit_message_or_title(
        &self,
        thread: &ThreadId,
        dir: &Path,
        staged_only: bool,
    ) -> Result<String> {
        match self.write_commit_message(Some(thread), dir, staged_only, FALLBACK_TIMEOUT) {
            Ok(Some(written)) => return Ok(written),
            Ok(None) => {}
            Err(error) if error.to_string().ends_with(CANCELLED) => return Err(error),
            Err(error) => log::warn!("couldn't write a commit message: {error}"),
        }
        Ok(self.thread_of(thread)?.title)
    }

    /// The written message for everything changed in `dir`, else `fallback`.
    pub(crate) fn commit_message_or(
        &self,
        thread: &ThreadId,
        dir: &Path,
        fallback: &str,
    ) -> String {
        match self.write_commit_message(Some(thread), dir, false, FALLBACK_TIMEOUT) {
            Ok(Some(written)) => written,
            Ok(None) => fallback.to_owned(),
            Err(error) => {
                log::warn!("couldn't write a commit message: {error}");
                fallback.to_owned()
            }
        }
    }

    /// The written title and body of `dir`'s pull request, else the given ones.
    pub(crate) fn pull_request_or(
        &self,
        thread: &ThreadId,
        dir: &Path,
        title: &str,
        body: &str,
    ) -> (String, String) {
        match self.write_pull_request(Some(thread), dir, FALLBACK_TIMEOUT) {
            Ok(Some(written)) => return written,
            Ok(None) => {}
            Err(error) => log::warn!("couldn't write the pull request: {error}"),
        }
        (title.to_owned(), body.to_owned())
    }

    /// A title and body for a pull request of `dir`'s branch. `None` when
    /// nothing writes one or the branch has no commit of its own.
    pub fn write_pull_request(
        &self,
        thread: Option<&ThreadId>,
        dir: &Path,
        timeout: Duration,
    ) -> Result<Option<(String, String)>> {
        let purpose = Purpose {
            source_control: true,
            cleanup: false,
            thread,
        };
        let writers = self.writers(purpose)?;
        if writers.is_empty() {
            return Ok(None);
        }
        let settings = self.settings()?;
        let Some(base) = perihelion_git::branch_base(dir)? else {
            return Ok(None);
        };
        let Some(changes) = perihelion_git::range_context(dir, &base)? else {
            return Ok(None);
        };
        let text = &settings.text_generation;
        let (_, own, _, custom) = Self::writing_style(text, dir, is_claude(&writers));
        let template = text
            .follow_pr_templates
            .then(|| perihelion_git::pull_request_template(dir, &base))
            .flatten();
        let head = perihelion_git::Repo::discover(dir)?.current_branch()?;
        let prompt = prompts::pull_request(
            base.strip_prefix("origin/").unwrap_or(&base),
            head.as_deref().unwrap_or("(detached)"),
            &changes,
            template.as_deref(),
            &own,
            custom,
        );
        Ok(self.write(purpose, &prompt, timeout)?.map(|v| {
            prompts::clean_pull_request(
                v["title"].as_str().unwrap_or_default(),
                v["body"].as_str().unwrap_or_default(),
            )
        }))
    }

    fn generator(&self, id: &str) -> Result<TextGenerator> {
        self.settings()?
            .text_generators
            .into_iter()
            .find(|g| g.id == id)
            .ok_or_else(|| Error::not_found("text generator", id))
    }

    fn generator_key(&self, generator: &TextGenerator) -> Result<String> {
        Ok(self
            .load_vars(&scope(&generator.id), &generator.key)?
            .pop()
            .map(|(_, value)| value)
            .unwrap_or_default())
    }

    /// Adds a text generator. `base_url` is read for a custom one only; the
    /// key goes into the secret store.
    pub fn add_text_generator(
        &self,
        kind: GeneratorKind,
        label: &str,
        base_url: &str,
        key: &str,
    ) -> Result<String> {
        let url = match kind {
            GeneratorKind::Custom => run::base_url(base_url).map_err(Error::Invalid)?,
            _ => kind.base_url().to_owned(),
        };
        let key = key.trim();
        if key.chars().any(char::is_control) {
            return Err(Error::Invalid(
                "The API key has characters that can't be sent.".to_owned(),
            ));
        }
        if key.is_empty() && kind != GeneratorKind::Custom {
            return Err(Error::Invalid("Enter an API key.".to_owned()));
        }
        let id = uuid::Uuid::now_v7().simple().to_string();
        let label = match label.trim() {
            "" if kind == GeneratorKind::Custom => url
                .split("://")
                .nth(1)
                .and_then(|rest| rest.split('/').next())
                .unwrap_or("Custom")
                .to_owned(),
            "" => kind.label().to_owned(),
            label => label.to_owned(),
        };
        let rows: Vec<EnvVar> = (!key.is_empty())
            .then(|| EnvVar {
                name: "API_KEY".to_owned(),
                value: key.to_owned(),
                sensitive: true,
                ..EnvVar::default()
            })
            .into_iter()
            .collect();
        let _secrets = self.secrets_write();
        let rows = self.store_vars(&scope(&id), VarKind::Env, &[], rows)?;
        let generator = TextGenerator {
            id: id.clone(),
            kind,
            label,
            base_url: url,
            enabled: true,
            key: rows.clone(),
            models: Vec::new(),
        };
        if let Err(error) = self.update_settings(|s| s.text_generators.push(generator)) {
            self.drop_secrets(&scope(&id), &rows, &[]);
            return Err(error);
        }
        Ok(id)
    }

    pub fn set_text_generator_enabled(&self, id: &str, enabled: bool) -> Result<AppSettings> {
        self.update_settings(|s| {
            for generator in s.text_generators.iter_mut().filter(|g| g.id == id) {
                generator.enabled = enabled;
            }
        })
    }

    /// Removes a text generator and its key. Settings that named it are turned
    /// off: nobody else gets the text the user sent there.
    pub fn remove_text_generator(&self, id: &str) -> Result<AppSettings> {
        let generator = self.generator(id)?;
        let _secrets = self.secrets_write();
        self.delete_secrets(&scope(id), &generator.key)?;
        let names =
            |model: &TextModel| matches!(model, TextModel::Generator { id: of, .. } if of == id);
        self.update_settings(|s| {
            s.text_generators.retain(|g| g.id != id);
            let text = &mut s.text_generation;
            if names(&text.model) {
                text.model = TextModel::Off;
            }
            if text.source_control_model.as_ref().is_some_and(names) {
                text.source_control_model = Some(TextModel::Off);
            }
            if s.voice.cleanup_model.as_ref().is_some_and(names) {
                s.voice.cleanup_model = Some(TextModel::Off);
            }
        })
    }

    /// Asks a text generator which models it has, and keeps the list.
    pub fn refresh_text_generator_models(&self, id: &str) -> Result<Vec<String>> {
        let generator = self.generator(id)?;
        let key = self.generator_key(&generator)?;
        let models = run::Api {
            kind: generator.kind,
            base_url: &generator.base_url,
            key: &key,
            label: &generator.label,
        }
        .models(&self.inner.data_dir.join(RUNS))
        .map_err(Error::Invalid)?;
        self.update_settings(|s| {
            for saved in s.text_generators.iter_mut().filter(|g| g.id == id) {
                saved.models.clone_from(&models);
            }
        })?;
        Ok(models)
    }

    /// Sends one tiny request, since some APIs list models without checking the
    /// key. Returns the model asked.
    pub fn test_text_generator(&self, id: &str, model: Option<&str>) -> Result<String> {
        let models = self.refresh_text_generator_models(id)?;
        let generator = self.generator(id)?;
        let small = |name: &&String| {
            name.split(|c: char| !c.is_ascii_alphabetic())
                .any(|word| matches!(word, "haiku" | "mini" | "flash" | "nano"))
        };
        let model = model
            .map(str::to_owned)
            .or_else(|| models.iter().find(small).or(models.first()).cloned())
            .ok_or_else(|| {
                Error::Invalid(format!("{} lists no models to test with.", generator.label))
            })?;
        let key = self.generator_key(&generator)?;
        run::Api {
            kind: generator.kind,
            base_url: &generator.base_url,
            key: &key,
            label: &generator.label,
        }
        .generate(
            &self.inner.data_dir.join(RUNS),
            &model,
            "Reply with OK.",
            FALLBACK_TIMEOUT,
        )
        .map_err(Error::Invalid)?;
        Ok(model)
    }
}

/// A name for a chat's branch, and the folders that have the branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrittenBranch {
    name: String,
    pub folders: Vec<PathBuf>,
}

fn is_claude(writers: &[Writer]) -> bool {
    matches!(writers.first(), Some(Writer::Agent(a, _)) if a.provider == "claude-code")
}

/// A small file of the repository; empty when it is missing, large, or a link
/// that leaves the repository.
fn repository_file(dir: &Path, name: &str) -> String {
    let read = || {
        let root = dir.canonicalize().ok()?;
        let path = root.join(name).canonicalize().ok()?;
        let meta = path.metadata().ok()?;
        // A link may point at a file whose content never leaves.
        let inside = path.strip_prefix(&root).ok()?;
        let secret = perihelion_git::is_secret_path(&path.file_name()?.to_string_lossy())
            || inside.iter().any(|part| part.eq_ignore_ascii_case(".git"));
        (!secret && meta.is_file() && meta.len() <= INSTRUCTIONS_BYTES)
            .then(|| std::fs::read_to_string(&path).ok())
            .flatten()
    };
    read().unwrap_or_default().trim().to_owned()
}
