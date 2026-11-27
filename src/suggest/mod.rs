//! EAR Suggest Engine: компактный префиксный индекс подсказок.

pub mod product_prefix;
pub mod trie;

pub use product_prefix::{ProductPrefixIndex, Suggestion as ProductSuggestion, SuggestionKind};
pub use trie::{SuggestIndex, Suggestion};
