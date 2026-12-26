//! Text generation settings: which model writes titles, branch names, commit
//! messages and pull requests, how it writes them, and the added model APIs.
//! Each function returns rows or a card, so a tab places them with one call.

use super::*;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::input::Textarea;
use perihelion_engine::{BranchNaming, GeneratorKind, TextGenerator, TextModel, WritingStyle};

/// What the text generation settings hold between frames.
pub(super) struct WritingPanel {
    /// The agents a model can be picked from.
    pub(super) agents: Vec<AgentChoice>,
    title_instructions: Entity<InputState>,
    prefix: Entity<InputState>,
    branch_instructions: Entity<TextareaState>,
    custom_instructions: Entity<TextareaState>,
    guide_instructions: Entity<TextareaState>,
    name: Entity<InputState>,
    base_url: Entity<InputState>,
    key: Entity<InputState>,
    kind: GeneratorKind,
    /// The generators being asked something; empty stands for the one being added.
    busy: HashSet<String>,
    /// The last answer about each, and whether it is an error.
    results: HashMap<String, (bool, SharedString)>,
    models_shown: HashSet<String>,
    confirm_remove: Option<String>,
    _saves: Vec<Subscription>,
}

impl WritingPanel {
    pub(super) fn new(
        settings: &AppSettings,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> Self {
        let text = &settings.text_generation;
        let title_instructions = new_input(
            window,
            cx,
            "e.g. Keep titles under 6 words",
            &settings.custom_title_instructions,
        );
        let prefix = new_input(window, cx, "No prefix", &text.branch_prefix);
        let branch_instructions = area(
            window,
            cx,
            "Use feature/ followed by the issue ID and a short description.",
            &text.branch_instructions,
        );
        let custom_instructions = area(
            window,
            cx,
            "Keep commit subjects under 60 characters. Keep pull request descriptions short and plain.",
            &text.custom_instructions,
        );
        let guide_instructions = area(
            window,
            cx,
            "Start with the public API. Skip generated files.",
            &settings.review_guide_instructions,
        );
        let saves = vec![
            cx.subscribe(
                &title_instructions,
                |this, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let value = read_text(&input, cx);
                        this.set(cx, |s| s.custom_title_instructions = value);
                    }
                },
            ),
            cx.subscribe(&prefix, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = read_text(&input, cx);
                    this.set(cx, |s| s.text_generation.branch_prefix = value);
                }
            }),
            cx.subscribe(
                &branch_instructions,
                |this, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let value = input.read(cx).value().to_string();
                        this.set(cx, |s| s.text_generation.branch_instructions = value);
                    }
                },
            ),
            cx.subscribe(
                &custom_instructions,
                |this, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let value = input.read(cx).value().to_string();
                        this.set(cx, |s| s.text_generation.custom_instructions = value);
                    }
                },
            ),
            cx.subscribe(
                &guide_instructions,
                |this, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let value = input.read(cx).value().to_string();
                        this.set(cx, |s| s.review_guide_instructions = value);
                    }
                },
            ),
        ];
        let key = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("API key")
        });
        Self {
            agents: Vec::new(),
            title_instructions,
            prefix,
            branch_instructions,
            custom_instructions,
            guide_instructions,
            name: new_input(window, cx, "Name (optional)", ""),
            base_url: new_input(window, cx, "http://localhost:11434/v1", ""),
            key,
            kind: GeneratorKind::OpenAi,
            busy: HashSet::new(),
            results: HashMap::new(),
            models_shown: HashSet::new(),
            confirm_remove: None,
            _saves: saves,
        }
    }

    /// Puts what `settings` hold into the fields that save as you type.
    pub(super) fn show(
        &self,
        settings: &AppSettings,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) {
        let text = &settings.text_generation;
        for (input, saved) in [
            (
                &self.title_instructions,
                &settings.custom_title_instructions,
            ),
            (&self.prefix, &text.branch_prefix),
        ] {
            if read_text(input, cx) != saved.trim() {
                input.update(cx, |input, cx| input.set_value(saved.clone(), window, cx));
            }
        }
        for (area, saved) in [
            (&self.branch_instructions, &text.branch_instructions),
            (&self.custom_instructions, &text.custom_instructions),
            (
                &self.guide_instructions,
                &settings.review_guide_instructions,
            ),
        ] {
            if area.read(cx).value() != saved.as_str() {
                area.update(cx, |area, cx| area.set_value(saved.clone(), window, cx));
            }
        }
    }

    /// Whether closing would lose a generator that is typed or still asked.
    pub(super) fn unfinished(&self, cx: &App) -> bool {
        !self.busy.is_empty()
            || [&self.name, &self.base_url, &self.key]
                .into_iter()
                .any(|input| !read_text(input, cx).is_empty())
    }

    pub(super) fn refresh_agents(&mut self, engine: &Engine) {
        self.agents = engine.workspace_agents();
    }
}

fn area(
    window: &mut Window,
    cx: &mut Context<SettingsView>,
    placeholder: &'static str,
    initial: &str,
) -> Entity<TextareaState> {
    let input = cx.new(|cx| {
        TextareaState::new(window, cx)
            .auto_grow(3, 8)
            .placeholder(placeholder)
    });
    if !initial.is_empty() {
        input.update(cx, |state, cx| {
            state.set_value(initial.to_owned(), window, cx)
        });
    }
    input
}

/// A row whose control needs the whole width, under its title.
fn stacked_row(
    look: &Look,
    title: &'static str,
    desc: &'static str,
    control: impl IntoElement,
) -> AnyElement {
    let scoped = scope_rows::row(look, title, control.into_any_element());
    v_flex()
        .px_4()
        .py_3()
        .gap_2()
        .child(
            v_flex()
                .gap_0p5()
                .child(div().text_sm().child(title))
                .child(div().text_xs().text_color(look.muted).child(desc))
                .children(
                    (scoped.note).map(|note| div().text_xs().text_color(look.muted).child(note)),
                ),
        )
        .child(scoped.control)
        .into_any_element()
}

impl SettingsView {
    /// The models that can write: the small one of each agent that can be run
    /// without tools, and the listed ones of each added generator.
    pub(super) fn text_models(&self) -> Vec<(SharedString, TextModel)> {
        let mut models = vec![
            ("Same as the chat's agent".into(), TextModel::Chat),
            ("Off".into(), TextModel::Off),
        ];
        for agent in &self.writing.agents {
            if matches!(agent.provider.as_str(), "claude-code" | "codex")
                && agent.available
                && !agent.needs_account
            {
                models.push((
                    format!("{}, small model", agent.label).into(),
                    TextModel::Agent {
                        agent: agent.id.clone(),
                        model: String::new(),
                    },
                ));
            }
        }
        for generator in self.settings.text_generators.iter().filter(|g| g.enabled) {
            for model in &generator.models {
                models.push((
                    format!("{}: {model}", generator.label).into(),
                    TextModel::Generator {
                        id: generator.id.clone(),
                        model: model.clone(),
                    },
                ));
            }
        }
        models
    }

    /// The model that writes, and what it is told about titles.
    pub(super) fn text_generation_rows(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let text = &self.settings.text_generation;
        let model = self.choice(
            "text-model",
            "Text generation model",
            self.text_models(),
            text.model.clone(),
            |s, v| s.text_generation.model = v,
            cx,
        );
        vec![
            setting_row(
                look,
                "Text generation model",
                Some("For thread titles, branch names and other generated text. Source control has its own setting. Text only goes to the provider you choose, never to another one.".into()),
                model,
            ),
            setting_row(
                look,
                "Thread title instructions",
                Some("Added to the prompt that writes thread titles.".into()),
                managed_note(
                    self.locked_by(&["custom_title_instructions"]),
                    div().w(px(280.)).child(
                        Input::new(&self.writing.title_instructions)
                            .px_3()
                            .h(theme::layout::input_h())
                            .disabled(self.locked_by(&["custom_title_instructions"]).is_some()),
                    ),
                ),
            ),
        ]
    }

    /// How new worktree branches are named.
    pub(super) fn branch_naming_rows(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let text = &self.settings.text_generation;
        let naming = self.segmented(
            "branch-naming",
            "Worktree branch naming",
            &[
                ("Static prefix", BranchNaming::Static),
                ("Semantic prefix", BranchNaming::Semantic),
                ("Custom instructions", BranchNaming::Custom),
            ],
            text.branch_naming,
            |this, v, _, cx| this.set(cx, |s| s.text_generation.branch_naming = v),
            cx,
        );
        let mut rows = vec![setting_row(
            look,
            "Worktree branch naming",
            Some("How new worktree branches are named from your first message.".into()),
            naming,
        )];
        match text.branch_naming {
            BranchNaming::Static => rows.push(setting_row(
                look,
                "Branch prefix",
                Some("For example, perihelion or perihelion/ produces perihelion/add-search. Leave empty for no prefix.".into()),
                managed_note(
                    self.locked_by(&["text_generation.branch_prefix"]),
                    div().w(px(220.)).child(
                        Input::new(&self.writing.prefix)
                            .px_3()
                            .h(theme::layout::input_h())
                            .disabled(
                                self.locked_by(&["text_generation.branch_prefix"]).is_some(),
                            ),
                    ),
                ),
            )),
            BranchNaming::Custom => rows.push(stacked_row(
                look,
                "Branch naming instructions",
                "Appended to the naming prompt. The model returns the complete branch name; no prefix or suffix is added.",
                managed_block(
                    self.locked_by(&["text_generation.branch_instructions"]),
                    Textarea::new(&self.writing.branch_instructions).disabled(
                        self.locked_by(&["text_generation.branch_instructions"])
                            .is_some(),
                    ),
                ),
            )),
            BranchNaming::Semantic => {}
        }
        rows
    }

    /// Who writes commit messages and pull requests, and in which style.
    pub(super) fn source_control_writing_rows(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let text = &self.settings.text_generation;
        let mut options = vec![("Use the text generation model".into(), None)];
        options.extend(
            self.text_models()
                .into_iter()
                .map(|(name, model)| (name, Some(model))),
        );
        let model = self.choice(
            "source-control-model",
            "Source control writer model",
            options,
            text.source_control_model.clone(),
            |s, v| s.text_generation.source_control_model = v,
            cx,
        );
        let style = self.segmented(
            "writing-style",
            "Commit and pull request writing",
            &[
                ("Repository conventions", WritingStyle::RepoConventions),
                ("Conventional Commits", WritingStyle::ConventionalCommits),
                ("Custom instructions", WritingStyle::Custom),
            ],
            text.style,
            |this, v, _, cx| this.set(cx, |s| s.text_generation.style = v),
            cx,
        );
        let templates = self.toggle(
            "follow-pr-templates",
            "Follow pull request templates",
            text.follow_pr_templates,
            |s, v| s.text_generation.follow_pr_templates = v,
            cx,
        );
        let style_note = match text.style {
            WritingStyle::RepoConventions => {
                "Commit messages and pull request titles and descriptions match each project's history."
            }
            WritingStyle::ConventionalCommits => {
                "Conventional Commit prefixes, with short pull request titles and descriptions."
            }
            WritingStyle::Custom => {
                "Your instructions shape commit messages and pull request titles and descriptions."
            }
        };
        let mut rows = vec![
            setting_row(
                look,
                "Source control writer model",
                Some("For commit messages and pull request text.".into()),
                model,
            ),
            setting_row(
                look,
                "Commit and pull request writing",
                Some(style_note.into()),
                style,
            ),
        ];
        if text.style == WritingStyle::Custom {
            rows.push(stacked_row(
                look,
                "Custom commit and pull request instructions",
                "Given to the model with the changes.",
                managed_block(
                    self.locked_by(&["text_generation.custom_instructions"]),
                    Textarea::new(&self.writing.custom_instructions).disabled(
                        self.locked_by(&["text_generation.custom_instructions"])
                            .is_some(),
                    ),
                ),
            ));
        }
        rows.push(setting_row(
            look,
            "Follow pull request templates",
            Some("Use the repository's pull request template when it has one.".into()),
            templates,
        ));
        rows
    }

    /// The agents and their models that can write a review guide.
    fn guide_models(&self) -> Vec<(SharedString, Option<TextModel>)> {
        let mut models = vec![("Use the source control writer model".into(), None)];
        for agent in &self.writing.agents {
            if !matches!(agent.provider.as_str(), "claude-code" | "codex")
                || !agent.available
                || agent.needs_account
            {
                continue;
            }
            let listed = agent
                .models
                .iter()
                .filter(|model| model.id != "default")
                .map(|model| (model.id.clone(), model.label.clone()));
            for (model, label) in
                std::iter::once((String::new(), "default model".to_owned())).chain(listed)
            {
                models.push((
                    format!("{}, {label}", agent.label).into(),
                    Some(TextModel::Agent {
                        agent: agent.id.clone(),
                        model,
                    }),
                ));
            }
        }
        models
    }

    /// The Guide tab of pull requests: whether it is there, who writes it and what it is told.
    pub(super) fn review_guide_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let on = self.settings.review_guides;
        let switch = self.toggle(
            "review-guides",
            "Review guides",
            on,
            |s, v| s.review_guides = v,
            cx,
        );
        let mut rows = vec![setting_row(
            look,
            "Review guides",
            Some("Add a Guide tab to pull requests. An agent explains the changes and points out decisions that need review.".into()),
            switch,
        )];
        if !on {
            return rows;
        }
        let model = self.choice(
            "review-guide-model",
            "Review guide model",
            self.guide_models(),
            self.settings.review_guide_model.clone(),
            |s, v| s.review_guide_model = v,
            cx,
        );
        rows.push(setting_row(
            look,
            "Review guide model",
            Some("Claude or Codex, which reads the pull request to write the guide. Text generators cannot.".into()),
            model,
        ));
        rows.push(stacked_row(
            look,
            "Review guide instructions",
            "Your preferences for review guides: what to show first, dwell on, or skip. The guide's format and coverage stay the same. A project can set its own in its defaults.",
            managed_block(
                self.locked_by(&["review_guide_instructions"]),
                Textarea::new(&self.writing.guide_instructions)
                    .disabled(self.locked_by(&["review_guide_instructions"]).is_some()),
            ),
        ));
        rows
    }

    /// The added model APIs and the form that adds one.
    pub(super) fn text_generator_rows(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = self
            .settings
            .text_generators
            .iter()
            .map(|generator| self.generator_row(look, generator, cx))
            .collect();
        rows.push(self.add_generator_form(look, cx));
        rows
    }

    fn generator_row(
        &self,
        look: &Look,
        generator: &TextGenerator,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = &self.writing;
        let id = generator.id.clone();
        let busy = panel.busy.contains(&id);
        let name = |what: &str| SharedString::from(format!("generator-{what}-{id}"));
        let enable = Switch::new(name("enabled"))
            .accessibility_label(format!("Enable {}", generator.label))
            .checked(generator.enabled)
            .on_click(cx.listener({
                let id = id.clone();
                move |this, checked: &bool, _, cx| {
                    let written = this.engine.set_text_generator_enabled(&id, *checked);
                    this.generators_changed(written, cx);
                }
            }));
        let test = Button::new(name("test"))
            .outline()
            .small()
            .label("Test")
            .loading(busy)
            .disabled(busy)
            .on_click(cx.listener({
                let id = id.clone();
                move |this, _, window, cx| {
                    this.ask_generator(id.clone(), window, cx, |engine, id| {
                        let model = engine.test_text_generator(id, None)?;
                        Ok(format!("{model} answered."))
                    })
                }
            }));
        let shown = panel.models_shown.contains(&id);
        let models = Button::new(name("models"))
            .ghost()
            .small()
            .label(if shown { "Hide models" } else { "Show models" })
            .disabled(busy)
            .on_click(cx.listener({
                let id = id.clone();
                move |this, _, window, cx| {
                    if !this.writing.models_shown.remove(&id) {
                        this.writing.models_shown.insert(id.clone());
                        this.ask_generator(id.clone(), window, cx, |engine, id| {
                            let models = engine.refresh_text_generator_models(id)?;
                            Ok(format!("{} models.", models.len()))
                        });
                    }
                    cx.notify();
                }
            }));
        let confirming = panel.confirm_remove.as_ref() == Some(&id);
        let remove = Button::new(name("remove"))
            .ghost()
            .small()
            .label(if confirming {
                "Confirm remove"
            } else {
                "Remove"
            })
            .disabled(busy)
            .on_click(cx.listener({
                let id = id.clone();
                move |this, _, _, cx| {
                    if this.writing.confirm_remove.as_ref() != Some(&id) {
                        this.writing.confirm_remove = Some(id.clone());
                        cx.notify();
                        return;
                    }
                    this.writing.confirm_remove = None;
                    let written = this.engine.remove_text_generator(&id);
                    this.generators_changed(written, cx);
                }
            }));
        let note = format!("{} · {}", generator.kind.label(), generator.base_url);
        v_flex()
            .child(setting_row_with(
                look,
                generator.label.clone().into(),
                note.into(),
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(test)
                    .child(models)
                    .child(remove)
                    .child(enable),
            ))
            .when_some(panel.results.get(&id), |this, (failed, text)| {
                this.child(answer(look, *failed, text.clone(), cx))
            })
            .when(shown && !generator.models.is_empty(), |this| {
                this.child(
                    div()
                        .px_4()
                        .pb_3()
                        .text_xs()
                        .font_family(look.mono.clone())
                        .text_color(look.muted)
                        .child(generator.models.join(", ")),
                )
            })
            .into_any_element()
    }

    fn add_generator_form(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let panel = &self.writing;
        let kinds: Vec<_> = GeneratorKind::ALL
            .iter()
            .map(|kind| (kind.label(), *kind))
            .collect();
        let kind = self.segmented(
            "generator-kind",
            "Kind of text generator",
            &kinds,
            panel.kind,
            |this, v, _, cx| {
                this.writing.kind = v;
                cx.notify();
            },
            cx,
        );
        let adding = panel.busy.contains("");
        let field =
            |input: &Entity<InputState>| Input::new(input).px_3().h(theme::layout::input_h());
        v_flex()
            .px_4()
            .py_3()
            .gap_2()
            .child(div().text_sm().child("Add a text generator"))
            .child(div().text_xs().text_color(look.muted).child(
                "Writes thread titles, commit messages and other short text without starting a coding agent. The API key is kept in the keychain.",
            ))
            .child(kind)
            .child(field(&panel.name))
            .when(panel.kind == GeneratorKind::Custom, |this| {
                this.child(field(&panel.base_url))
            })
            .child(field(&panel.key))
            .child(
                h_flex().child(div().flex_1()).child(
                    Button::new("generator-add")
                        .primary()
                        .small()
                        .label("Add generator")
                        .loading(adding)
                        .disabled(adding)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.add_generator(window, cx)),
                        ),
                ),
            )
            .when_some(panel.results.get(""), |this, (failed, text)| {
                this.child(answer(look, *failed, text.clone(), cx))
            })
            .into_any_element()
    }

    /// Reads back what an engine call wrote to the generator settings.
    fn generators_changed(
        &mut self,
        written: perihelion_engine::Result<AppSettings>,
        cx: &mut Context<Self>,
    ) {
        match written {
            Ok(written) => {
                for settings in [&mut self.settings, &mut self.saved_settings] {
                    settings.text_generators = written.text_generators.clone();
                    settings.text_generation = written.text_generation.clone();
                }
                cx.emit(SettingsEvent::SettingsChanged(Box::new(
                    self.settings.clone(),
                )));
            }
            Err(error) => self.notice = Some(error.to_string().into()),
        }
        cx.notify();
    }

    /// Runs a call that reaches the generator `id` off the UI thread.
    fn ask_generator(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        ask: fn(&Engine, &str) -> perihelion_engine::Result<String>,
    ) {
        if !self.writing.busy.insert(id.clone()) {
            return;
        }
        self.writing.results.remove(&id);
        let (engine, asked) = (self.engine.clone(), id.clone());
        let task = cx.background_spawn(async move { ask(&engine, &asked) });
        cx.spawn_in(window, async move |this, cx| {
            let answer = task.await;
            let _ = this.update(cx, |this, cx| {
                this.writing.busy.remove(&id);
                let answer = match answer {
                    Ok(text) => (false, text.into()),
                    Err(error) => (true, error.to_string().into()),
                };
                this.writing.results.insert(id, answer);
                // The model list is saved with the generator.
                let written = this.engine.settings();
                this.generators_changed(written, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn add_generator(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.writing.busy.insert(String::new()) {
            return;
        }
        self.writing.results.remove("");
        let kind = self.writing.kind;
        let name = read_text(&self.writing.name, cx);
        let url = read_text(&self.writing.base_url, cx);
        let key = read_text(&self.writing.key, cx);
        let engine = self.engine.clone();
        let task = cx.background_spawn(async move {
            let id = engine.add_text_generator(kind, &name, &url, &key)?;
            // Its models make it selectable; a failure is shown on its row.
            let listed = engine.refresh_text_generator_models(&id);
            Ok::<_, perihelion_engine::Error>((id, listed.err().map(|error| error.to_string())))
        });
        cx.spawn_in(window, async move |this, cx| {
            let added = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.writing.busy.remove("");
                match added {
                    Ok((id, failed)) => {
                        for input in [
                            &this.writing.name,
                            &this.writing.base_url,
                            &this.writing.key,
                        ] {
                            clear_input(input, window, cx);
                        }
                        if let Some(error) = failed {
                            this.writing.results.insert(id, (true, error.into()));
                        }
                    }
                    Err(error) => {
                        let error = (true, error.to_string().into());
                        this.writing.results.insert(String::new(), error);
                    }
                }
                let written = this.engine.settings();
                this.generators_changed(written, cx);
            });
        })
        .detach();
        cx.notify();
    }
}

/// [`setting_row`] with a title known only at run time.
fn setting_row_with(
    look: &Look,
    title: SharedString,
    desc: SharedString,
    control: impl IntoElement,
) -> AnyElement {
    h_flex()
        .px_4()
        .py_3()
        .flex_wrap()
        .gap_x_4()
        .gap_y_2()
        .items_center()
        .child(
            v_flex()
                .flex_1()
                .min_w(px(140.))
                .gap_0p5()
                .child(div().text_sm().child(title))
                .child(div().text_xs().text_color(look.muted).child(desc)),
        )
        .child(control)
        .into_any_element()
}

fn answer(look: &Look, failed: bool, text: SharedString, cx: &App) -> AnyElement {
    div()
        .px_4()
        .pb_2()
        .text_xs()
        .text_color(if failed {
            cx.theme().danger
        } else {
            look.added
        })
        .child(text)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::writer::test_server::model_server;
    use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_refused_write_puts_the_saved_text_back(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&data.path().join("data")).unwrap();
        let dir = data.path().join("a");
        std::fs::create_dir(&dir).unwrap();
        let project = engine.add_project(&dir).unwrap().id;
        cx.update(gpui_kit::init);
        let mut view = None;
        let frame = cx.open_window(size(px(1000.), px(800.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.select_tab(SettingsTab::Worktrees, window, cx);
                view.set_scope(Some(project.clone()), window, cx);
                let prefix = view.writing.prefix.clone();
                prefix.update(cx, |input, cx| input.set_value("typed", window, cx));
                view.set(cx, |s| s.text_generation.branch_prefix = "typed".into());
            });
            window.render_frame(app);
            let saved = engine.settings().unwrap().text_generation.branch_prefix;
            assert_ne!(saved, "typed");
            assert_eq!(view.read(app).writing.prefix.read(app).value(), saved);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_generator_is_added_with_its_models_and_removed(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let url = model_server(r#"{"data":[{"id":"mini"}]}"#.to_owned());
        cx.update(gpui_kit::init);
        let mut view = None;
        let frame = cx.open_window(size(px(1000.), px(800.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.writing.kind = GeneratorKind::Custom;
                view.writing
                    .base_url
                    .update(cx, |input, cx| input.set_value(url.clone(), window, cx));
                view.add_generator(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        let added = engine.settings().unwrap().text_generators;
        assert_eq!(added[0].models, ["mini"]);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.settings.text_generators, added);
            assert!(view.writing.base_url.read(cx).value().is_empty());
            assert!(
                view.writing.results.is_empty(),
                "{:?}",
                view.writing.results
            );
        });
        let id = added[0].id.clone();
        view.update(cx, |view, cx| {
            let written = view.engine.remove_text_generator(&id);
            view.generators_changed(written, cx);
            assert!(view.settings.text_generators.is_empty());
        });
    }
}
