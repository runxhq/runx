//! A skill's page, `view.html`: one self-contained HTML file, written by the
//! agent that made the package, that lays out what the package's methods
//! return. runx draws none of it. A client frames the page and hands it the
//! results of the package's own methods, which it asks for by name.

/// Where a package keeps its page.
pub const VIEW_FILE: &str = "view.html";
