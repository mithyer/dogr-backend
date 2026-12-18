//! What `hello` announces: the features a client reads once, instead of probing for each call.

/// The features every core announces.
pub const FEATURES: &[&str] = &[
    "framed",
    "attach",
    "events",
    "status",
    "shell",
    "resize_notifications",
    "automatic_input",
    "size_control",
    "restart_environment",
    "put_chunks",
    // A client can page history: `terminal.history.fetch`, `.metrics` and the `history` event, which it needs together.
    "paged_history",
    // A client can search a terminal's whole history in windows of lines: `terminal.history.search`.
    "disk_search",
    // `terminal.history.fetch` takes `max_bytes` (a page is cut to a cost) and `plain` (text only, no styles or links).
    "history_fetch_options",
    // `terminal.history.search` takes `regex`: the query is a regular expression.
    "regex_search",
    crate::network::FEATURE,
];

/// The feature of a core that reports the questions macOS asks about protected folders (`server.status.folder_access`).
/// It is not in [`FEATURES`] because only a core that runs from the Dogr Backend app on a Mac has it.
pub const FOLDER_ACCESS_FEATURE: &str = "folder_access";

/// The features one core announces in `hello`: [`FEATURES`] and, for a core that reports the folder questions,
/// [`FOLDER_ACCESS_FEATURE`].
///
/// * `folder_access` - whether this core reports the questions macOS asks (`platform::reports_folder_access`).
// TEST:features::tests[the_folder_feature_is_announced_only_by_a_core_that_reports_it]
pub fn announced(folder_access: bool) -> Vec<String> {
    let mut features: Vec<String> = FEATURES.iter().map(|m| m.to_string()).collect();
    if folder_access {
        features.push(FOLDER_ACCESS_FEATURE.to_string());
    }
    features
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_feature_is_announced_only_by_a_core_that_reports_it() {
        let plain = announced(false);
        assert_eq!(plain.len(), FEATURES.len());
        assert!(!plain.iter().any(|f| f == FOLDER_ACCESS_FEATURE));
        let watching = announced(true);
        assert_eq!(watching.last().map(String::as_str), Some("folder_access"));
        // Nothing else changes: a client that does not know the feature sees the same list plus one name.
        assert_eq!(&watching[..FEATURES.len()], &plain[..]);
    }
}
