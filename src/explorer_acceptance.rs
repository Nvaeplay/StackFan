//! Acceptance tests for splitting a window with a file manager, kept apart
//! from the modules they test. Everything here runs offscreen: test doubles
//! and plain data stand in for windows, Explorer and the desktop. Nothing is
//! shown, focused, launched or moved on the machine running the tests, so
//! what only a live desktop can show (real Explorer timing, DWM borders,
//! FancyZones reacting) is reported by QA, not asserted here.

mod shell;
mod workspace;
