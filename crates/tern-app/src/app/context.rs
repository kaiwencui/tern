//! Native right-click context menus for panes and tabs.

use objc2::rc::Retained;
use objc2::{MainThreadOnly, sel};
use objc2_app_kit::{NSEvent, NSMenu, NSMenuItem, NSView, NSWindow};
use objc2_foundation::NSString;
use tern_config::{Action, Direction};

use super::{App, CloseTarget};
use crate::links::ClickTarget;

pub struct PaneContext {
    pub target: Option<ClickTarget>,
    pub has_selection: bool,
    pub pane_count: usize,
    pub is_zoomed: bool,
}

#[derive(Clone, Debug)]
pub(super) enum ContextAction {
    OpenTarget(ClickTarget),
    CopyText(String),
    Do { window: u64, action: Action },
    CloseOtherTabs(u64),
}

struct MenuBuilder<'a> {
    app: &'a App,
    window: u64,
    menu: Retained<NSMenu>,
    actions: Vec<ContextAction>,
}

impl<'a> MenuBuilder<'a> {
    fn new(app: &'a App, window: u64) -> Self {
        let menu = NSMenu::new(app.mtm);
        menu.setAutoenablesItems(false);
        Self {
            app,
            window,
            menu,
            actions: Vec::new(),
        }
    }

    fn item(&mut self, title: &str, enabled: bool, action: ContextAction) {
        // SAFETY: performContextAction: is defined on AppDelegate and takes the sender.
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(self.app.mtm),
                &NSString::from_str(title),
                Some(sel!(performContextAction:)),
                &NSString::from_str(""),
            )
        };
        // SAFETY: AppDelegate lives for the lifetime of the app.
        unsafe { item.setTarget(Some(&*self.app.delegate)) };
        item.setTag(self.actions.len() as isize + 1);
        item.setEnabled(enabled);
        self.actions.push(action);
        self.menu.addItem(&item);
    }

    fn act(&mut self, title: &str, enabled: bool, action: Action) {
        self.item(
            title,
            enabled,
            ContextAction::Do {
                window: self.window,
                action,
            },
        );
    }

    fn sep(&self) {
        self.menu.addItem(&NSMenuItem::separatorItem(self.app.mtm));
    }

    fn pop_up(self, event: &NSEvent, view: &NSView) {
        *self.app.context_actions.borrow_mut() = self.actions;
        self.app.desktop.pop_up_menu(&self.menu, event, view);
    }
}

impl App {
    pub fn show_pane_context_menu(
        &self,
        view: &NSView,
        event: &NSEvent,
        window_id: u64,
        ctx: PaneContext,
    ) {
        let mut mb = MenuBuilder::new(self, window_id);

        if let Some(target) = ctx.target {
            let (open_label, copy_label, copy_text) = match &target {
                ClickTarget::Url(url) => ("Open Link", "Copy Link", url.clone()),
                ClickTarget::File(file) => (
                    "Open File",
                    "Copy Path",
                    file.path.to_string_lossy().into_owned(),
                ),
            };
            mb.item(open_label, true, ContextAction::OpenTarget(target));
            mb.item(copy_label, true, ContextAction::CopyText(copy_text));
            mb.sep();
        }

        mb.act("Copy", ctx.has_selection, Action::Copy);
        mb.act("Paste", self.clipboard.has_text(), Action::Paste);
        mb.act("Select All", true, Action::SelectAll);
        mb.act(
            "Select Last Command Output",
            true,
            Action::SelectCommandOutput,
        );
        mb.sep();

        mb.act("Split Right", true, Action::Split(Direction::Right));
        mb.act("Split Down", true, Action::Split(Direction::Down));
        if ctx.pane_count > 1 || ctx.is_zoomed {
            mb.act(
                if ctx.is_zoomed {
                    "Unzoom Split"
                } else {
                    "Zoom Split"
                },
                true,
                Action::ToggleZoom,
            );
            mb.act("Equalize Splits", true, Action::EqualizeSplits);
        }
        mb.sep();

        mb.act("Find…", true, Action::Find);
        mb.act("Clear", true, Action::Clear);
        mb.sep();

        mb.act(
            if ctx.pane_count > 1 {
                "Close Pane"
            } else {
                "Close Tab"
            },
            true,
            Action::ClosePane,
        );

        mb.pop_up(event, view);
    }

    pub fn show_tab_context_menu(
        &self,
        owner: &NSWindow,
        event_window: &NSWindow,
        event: &NSEvent,
        tab_id: u64,
    ) -> bool {
        let Some(view) = event_window.contentView().or_else(|| owner.contentView()) else {
            return false;
        };
        let has_siblings = crate::window::has_sibling_tabs(owner);
        let mut mb = MenuBuilder::new(self, tab_id);

        mb.act("Rename Tab…", true, Action::RenameTab);
        mb.act("New Tab Here", true, Action::NewTab);
        mb.sep();

        mb.act(
            "Move Tab to New Window",
            has_siblings,
            Action::MoveTabToNewWindow,
        );
        mb.act(
            "Merge All Windows",
            self.has_multiple_window_groups(),
            Action::MergeAllWindows,
        );
        mb.sep();

        mb.act("Close Tab", true, Action::CloseTab);
        if has_siblings {
            mb.item(
                "Close Other Tabs",
                true,
                ContextAction::CloseOtherTabs(tab_id),
            );
        }

        mb.pop_up(event, &view);
        true
    }

    pub(super) fn perform_context_action(&self, tag: isize) {
        let Some(action) = crate::menu::by_tag(&self.context_actions.borrow(), tag).cloned() else {
            return;
        };
        match action {
            ContextAction::OpenTarget(target) => self.open_target(&target),
            ContextAction::CopyText(text) => self.clipboard.set_text(&text),
            ContextAction::Do { window, action } => {
                if self.window(window).is_some() {
                    self.perform(action, Some(window));
                }
            }
            ContextAction::CloseOtherTabs(keep_id) => {
                let Some(win) = self.window(keep_id) else {
                    return;
                };
                let others: Vec<u64> = win
                    .tabbedWindows()
                    .map(|tabs| {
                        tabs.iter()
                            .filter_map(|w| self.id_of(&w))
                            .filter(|&id| id != keep_id)
                            .collect()
                    })
                    .unwrap_or_default();
                for id in others {
                    self.request_close(CloseTarget::Tab(id));
                }
            }
        }
    }
}
