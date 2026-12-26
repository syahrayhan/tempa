//! "Compact idle threads" on a Claude provider's page: the choice for every
//! account on the terminal one, an override on each named account.

use perihelion_engine::IdleCompaction;

use super::*;

const WHAT: &str = "When to compact an idle Claude thread over 200,000 tokens: after you return, just before its prompt cache expires, or never. Each Claude provider can override this.";

impl SettingsView {
    pub(super) fn render_idle_compaction(
        &self,
        scope: String,
        named: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chosen = if named {
            self.settings.account_idle_compaction.get(&scope).copied()
        } else {
            Some(self.settings.idle_compaction)
        };
        let label =
            |mode: Option<IdleCompaction>| mode.map_or("Use default", IdleCompaction::label);
        let locked = self.locked_by(&[if named {
            "account_idle_compaction"
        } else {
            "idle_compaction"
        }]);
        let view = cx.entity().downgrade();
        let control = Button::new("idle-compaction-mode")
            .outline()
            .small()
            .label(label(chosen))
            .icon(IconName::ChevronDown)
            .disabled(locked.is_some())
            .accessibility_label(format!("Compact idle threads: {}", label(chosen)))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                named
                    .then_some(None)
                    .into_iter()
                    .chain(IdleCompaction::ALL.map(Some))
                    .fold(menu, |menu, mode| {
                        let (view, scope) = (view.clone(), scope.clone());
                        menu.item(
                            PopupMenuItem::new(label(mode))
                                .checked(mode == chosen)
                                .on_click(move |_, _, cx| {
                                    let _ = view.update(cx, |this, cx| {
                                        this.set_idle_compaction(&scope, named, mode, cx)
                                    });
                                }),
                        )
                    })
            });
        setting_row(
            look,
            "Compact idle threads",
            Some(WHAT.into()),
            managed::managed_note(locked, control),
        )
    }

    /// `None` puts a named account back on the choice for every account.
    fn set_idle_compaction(
        &mut self,
        scope: &str,
        named: bool,
        mode: Option<IdleCompaction>,
        cx: &mut Context<Self>,
    ) {
        self.set(cx, |settings| match mode {
            Some(mode) if named => {
                settings.account_idle_compaction.insert(scope.into(), mode);
            }
            None => {
                settings.account_idle_compaction.remove(scope);
            }
            Some(mode) => settings.idle_compaction = mode,
        });
    }
}
