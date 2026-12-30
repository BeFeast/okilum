//! #1621: rows above an edit that change height while it is laid out (a
//! rendered block drawn as source for a frame, then rendered again) never
//! move the view. The caret moves down one row per Enter, or stays where it
//! is while the view follows it at the bottom edge, and never leaves the view.
mod support;

pub use support::{assert_held, draw, Frame};

#[cfg(test)]
mod tests;
