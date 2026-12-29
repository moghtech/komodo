//! Deserializers for custom behavior and backward compatibility.

mod file_contents;
mod item_or_vec;
mod maybe_string_i64;
mod multiline_or_pairs;
mod permission;
mod string_list;

pub use file_contents::*;
pub use item_or_vec::*;
pub use maybe_string_i64::*;
pub use multiline_or_pairs::*;
pub use string_list::*;
