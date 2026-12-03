//! The shell side of a speech session (SL-01): the setup answer with the checked
//! model files, and the start and the end of the one session.

pub mod capture;
pub mod controller;
mod engines;
pub mod feed;
pub(crate) mod flight;
#[cfg(test)]
mod journal_tests;
pub mod machine;
pub mod model_check;
#[cfg(test)]
mod page_tests;
pub mod policy;
pub(crate) mod test_phrase;
#[cfg(test)]
mod test_phrase_tests;
#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;
mod voice;

pub use controller::{PageId, Session};
