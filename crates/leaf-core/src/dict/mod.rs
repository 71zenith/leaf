pub mod deinflect;
pub mod import;
pub mod lookup;

pub use deinflect::deinflect_word;
pub use import::{
    DictMetadata, ImportedDictSummary, flatten_structured_content, import_yomitan_path,
    import_yomitan_zip, list_dictionaries, normalize_expression, remove_dictionary,
    set_dictionary_priority, toggle_dictionary,
};
pub use lookup::{
    DictDefinitionBlock, DictReader, GroupedEntry, LookupResult, ScanWindow, word_span_at_char,
};
