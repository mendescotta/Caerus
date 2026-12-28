// SPDX-License-Identifier: GPL-3.0-or-later
//! Which packages the table lists for the current search and filters, and the
//! line that says so.
use super::Inner;
use crate::backend::custom_filters::{filter_hides, ActiveFilter};
use crate::backend::package::{FilterMode, Package, PkgMark, PkgState, ORPHANED_MAINTAINER};
use gtk::prelude::*;

/// Whether `p` passes the search, the repository and the filter.
pub(super) fn lists(inner: &Inner, p: &Package) -> bool {
    let query = inner.current_search.borrow();
    if !query.is_empty() {
        let q = query.to_lowercase();
        let name_match = p.name.to_lowercase().contains(&q);
        let desc_match = !inner.search_name_only.get() && p.short_desc.to_lowercase().contains(&q);
        if !name_match && !desc_match {
            return false;
        }
    }
    if let Some(repo) = inner.current_repo_filter.borrow().as_deref() {
        if p.repository.as_deref() != Some(repo) {
            return false;
        }
    }
    match &*inner.current_filter.borrow() {
        ActiveFilter::Preset(FilterMode::All) => true,
        ActiveFilter::Preset(FilterMode::Installed) => {
            matches!(p.state, PkgState::Installed | PkgState::Upgradable)
        }
        ActiveFilter::Preset(FilterMode::NotInstalled) => p.state == PkgState::NotInstalled,
        ActiveFilter::Preset(FilterMode::Upgradable) => p.state == PkgState::Upgradable,
        ActiveFilter::Preset(FilterMode::OnHold) => p.state == PkgState::OnHold,
        ActiveFilter::Preset(FilterMode::Marked) => p.mark != PkgMark::None,
        ActiveFilter::Preset(FilterMode::Orphaned) => p.is_orphan,
        ActiveFilter::Preset(FilterMode::RepoLocked) => p.is_repolocked,
        ActiveFilter::Preset(FilterMode::Unmaintained) => p.maintainer == ORPHANED_MAINTAINER,
        ActiveFilter::Custom { patterns, kind, .. } => !filter_hides(*kind, patterns, &p.name),
    }
}

/// Name relevance precedes the selected column sort while a query is active.
pub(super) fn search_rank(name: &str, query: &str) -> u8 {
    let name = name.to_lowercase();
    if name == query {
        0
    } else if name.starts_with(query) {
        1
    } else if name.contains(query) {
        2
    } else {
        3
    }
}

pub(super) fn update_results(inner: &Inner) {
    let count = inner
        .selection
        .borrow()
        .as_ref()
        .map_or(0, ListModelExt::n_items);
    let summary = summary(inner, count);
    inner.filter_summary.set_text(&summary);
    inner
        .filter_summary
        .update_property(&[gtk::accessible::Property::Description(&summary)]);
    // A refresh must not replace already available rows with a blank loading page.
    let published = inner.store.list().n_items() > 0;
    if let Some(message) = inner.load_message.borrow().as_ref().filter(|_| !published) {
        inner.message.set_text(message);
        inner.result_stack.set_visible_child_name("message");
    } else if count == 0 {
        inner.message.set_text("No packages match your search and filters. Clear filters or refresh repositories to try again.");
        inner.result_stack.set_visible_child_name("message");
    } else {
        inner.result_stack.set_visible_child_name("list");
    }
}

fn summary(inner: &Inner, count: u32) -> String {
    let filter = crate::ui::filter_sidebar::filter_label(&inner.current_filter.borrow());
    let query = inner.current_search.borrow();
    let repository = inner.current_repo_filter.borrow();
    let summary = format!(
        "{count} results · {filter}{}{}{}",
        if inner.search_name_only.get() {
            " · Names only"
        } else {
            ""
        },
        if query.is_empty() {
            String::new()
        } else {
            format!(" · Search: {query}")
        },
        repository.as_ref().map_or_else(String::new, |r| format!(
            " · Repository: {}",
            crate::backend::repo_names::display_repo(r)
        ))
    );
    if inner.store.list().n_items() > 0 {
        inner.load_message.borrow().as_ref().map_or_else(
            || summary.clone(),
            |message| format!("{summary} · {message} Showing existing data."),
        )
    } else {
        summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_names_rank_before_prefix_substring_and_description_matches() {
        let mut names = vec!["web-browser", "firefox-esr", "my-firefox-theme", "firefox"];
        names.sort_by_key(|name| search_rank(name, "firefox"));
        assert_eq!(
            names,
            ["firefox", "firefox-esr", "my-firefox-theme", "web-browser"]
        );
        assert_eq!(search_rank("Firefox", "firefox"), 0);
    }
}
