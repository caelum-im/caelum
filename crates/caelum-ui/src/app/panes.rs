// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The window's parts that redraw apart from each other. GPUI redraws a
//! view, and every view around it, when it is notified, and each frame of
//! an animation notifies the view it is in. Were the window one view, a
//! pulsing dot or a fading button would rebuild the conversation list and
//! every message on screen for each frame.
//!
//! The state stays in [`CaelumApp`], and a change to it redraws every pane.
//! What moves by itself only redraws the pane it is in: nothing is drawn in
//! the app's own view, as notifying that one counts as a change.

use gpui::{
    AnyElement, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    StyleRefinement, Styled as _, Subscription, WeakEntity, Window, div,
};

use super::{CaelumApp, RAIL_WIDTH, SIDE_WIDTH, SIDEBAR_WIDTH};
use crate::theme::Palette;
use crate::zoom::px;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// The whole window, with the other panes in it. Never kept between
    /// frames: a view that is drawn again draws the kept ones inside it
    /// again too, so only the innermost can be kept.
    Window,
    /// The rail, the conversation list and the account panel.
    Side { narrow: bool },
    /// The open conversation's messages.
    Timeline,
    /// The member list beside a group chat.
    Members,
}

pub(super) struct Pane {
    app: WeakEntity<CaelumApp>,
    kind: Kind,
    /// Frames drawn, for tests.
    #[cfg(test)]
    pub(super) drawn: usize,
    _app_changes: Subscription,
}

impl Render for Pane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.drawn += 1;
        }
        let Some(app) = self.app.upgrade() else {
            return div().into_any_element();
        };
        let palette = Palette::get(cx);
        let content = app.update(cx, |app, cx| match self.kind {
            Kind::Window => Some(app.render_window(window, cx)),
            Kind::Side { narrow } => Some(app.render_side(&palette, narrow, window, cx)),
            Kind::Timeline => app.render_open_timeline(&palette, window, cx),
            Kind::Members => app.render_members(&palette, window, cx),
        });
        // A kept view is laid out from its own root, which must fill it.
        let root = div().flex().size_full();
        match self.kind {
            Kind::Window | Kind::Timeline => root.flex_col(),
            Kind::Side { .. } | Kind::Members => root,
        }
        .children(content)
        .into_any_element()
    }
}

pub(super) struct Panes {
    pub(super) window: Entity<Pane>,
    pub(super) wide_side: Entity<Pane>,
    narrow_side: Entity<Pane>,
    pub(super) timeline: Entity<Pane>,
    pub(super) members: Entity<Pane>,
}

impl Panes {
    pub(super) fn new(cx: &mut Context<CaelumApp>) -> Self {
        let app = cx.entity();
        let mut pane = |kind| {
            cx.new(|cx| Pane {
                app: app.downgrade(),
                kind,
                #[cfg(test)]
                drawn: 0,
                _app_changes: cx.observe(&app, |_, _, cx| cx.notify()),
            })
        };
        Self {
            window: pane(Kind::Window),
            wide_side: pane(Kind::Side { narrow: false }),
            narrow_side: pane(Kind::Side { narrow: true }),
            timeline: pane(Kind::Timeline),
            members: pane(Kind::Members),
        }
    }

    pub(super) fn side(&self, narrow: bool) -> AnyElement {
        let style = StyleRefinement::default();
        if narrow {
            self.narrow_side.clone().cached(style.size_full())
        } else {
            self.wide_side
                .clone()
                .cached(style.flex_none().w(px(RAIL_WIDTH + SIDEBAR_WIDTH)).h_full())
        }
        .into_any_element()
    }

    pub(super) fn timeline(&self) -> AnyElement {
        self.timeline
            .clone()
            .cached(StyleRefinement::default().flex_1().min_h_0().w_full())
            .into_any_element()
    }

    /// Fills a phone's screen, and beside a conversation is as wide as the
    /// details are.
    pub(super) fn members(&self, narrow: bool) -> AnyElement {
        let style = StyleRefinement::default();
        self.members
            .clone()
            .cached(match narrow {
                true => style.size_full(),
                false => style.flex_none().w(px(SIDE_WIDTH)).h_full(),
            })
            .into_any_element()
    }
}
