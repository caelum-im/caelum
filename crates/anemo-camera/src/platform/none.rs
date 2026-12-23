//! No camera.

use std::convert::Infallible;
use std::time::Duration;

use crate::{Picture, Problem};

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
