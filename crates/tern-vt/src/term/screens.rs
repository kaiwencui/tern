//! The saved cursor, the alternate screen, full reset and DECCOLM.

use std::collections::VecDeque;

use super::{Cursor, ModeFlags, Term, default_tabs};
use crate::cell::Cell;
use crate::{ProgressState, Report};

impl Term {
    /// DECSC.
    pub(crate) fn save_cursor(&mut self) {
        let s = self.screen_mut();
        s.saved = s.cursor.clone();
    }

    /// DECRC.
    pub(crate) fn restore_cursor(&mut self) {
        let s = self.screen_mut();
        s.cursor = s.saved.clone();
    }

    /// Setting mode 1049.
    pub(crate) fn enter_alternate(&mut self) {
        if self.on_alt {
            return;
        }
        self.primary.saved = self.primary.cursor.clone();
        self.alternate.cursor = self.primary.cursor.clone();
        self.on_alt = true;
        let blank = self.alternate.cursor.pen.blank();
        self.alternate.grid.clear(blank);
        self.kitty_flags = self.alternate.kitty.back().copied().unwrap_or(0);
        self.selection = None;
        self.touch_all();
    }

    /// Resetting mode 1049.
    pub(crate) fn leave_alternate(&mut self) {
        if !self.on_alt {
            return;
        }
        self.on_alt = false;
        self.kitty_flags = self.primary.kitty.back().copied().unwrap_or(0);
        self.selection = None;
        self.touch_all();
    }

    /// RIS.
    pub(crate) fn full_reset(&mut self) {
        // Mode 2026 is reset too: an update under way ends as if the program
        // had reset the mode, and its time limit goes with it.
        self.set_sync(false);
        self.sync.deadline = None;
        self.on_alt = false;
        self.history.clear(&mut self.primary.grid.slots);
        for screen in [&mut self.primary, &mut self.alternate] {
            screen.grid.clear(Cell::DEFAULT);
            screen.cursor = Cursor::default();
            screen.saved = Cursor::default();
            screen.kitty = VecDeque::new();
        }
        self.scrolled = 0;
        self.gl = 0;
        self.program_look = None;
        self.redraw = true;
        self.top = 0;
        self.bottom = self.rows - 1;
        self.tabs = default_tabs(self.cols);
        if self.title.take().is_some() {
            self.report_title();
        }
        self.titles = VecDeque::new();
        self.cwd = None;
        self.selection = None;
        self.kitty_flags = 0;
        self.modes = ModeFlags::default();
        self.report(Report::ProgressChanged(ProgressState::Cleared));
        self.touch_all();
    }

    /// Setting or resetting mode 3.
    pub(crate) fn column_mode(&mut self) {
        // The region is the whole screen again and the cursor goes home,
        // also on a screen of one row (where DECSTBM itself would refuse a
        // one-line region).
        self.top = 0;
        self.bottom = self.rows - 1;
        self.home();
        let blank = self.cursor().pen.blank();
        self.screen_mut().grid.clear(blank);
        self.touch_all();
    }
}
