//! AI jobs: each builds a [`crate::JsonRequest`] from a versioned prompt
//! template, runs it through the [`crate::Router`] and validates the answer.

pub mod guess_task_properties;

pub use guess_task_properties::{GuessInput, GuessOutcome, guess_task_properties};
