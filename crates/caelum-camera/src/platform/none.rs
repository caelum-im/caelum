// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! No camera, and no screen.

use std::convert::Infallible;
use std::time::Duration;

use crate::{Listen, Picture, Problem, ScreenProblem};

pub fn is_there() -> bool {
    false
}

pub struct Camera(Infallible);

impl Camera {
    pub fn open() -> Result<Self, Problem> {
        Err(Problem::NotThere)
    }

    pub fn next(&mut self, _: Duration) -> Result<Option<Picture>, Problem> {
        match self.0 {}
    }
}

pub struct Screen(Infallible);

impl Screen {
    pub fn choose() -> Result<Option<Self>, ScreenProblem> {
        Err(ScreenProblem::NotSupported)
    }

    pub fn next(&mut self, _: Duration) -> Result<Option<Picture>, ScreenProblem> {
        match self.0 {}
    }

    pub fn listen(&mut self, _: Listen) -> bool {
        match self.0 {}
    }

    pub fn is_over(&self) -> bool {
        match self.0 {}
    }
}
