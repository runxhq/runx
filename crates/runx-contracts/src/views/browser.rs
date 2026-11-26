//! A run's browser tab as the person sees it (control.md §12): the one view
//! that isn't a fold of records, read live from the browser executor that
//! serves the run's binding.

use serde::{Deserialize, Serialize};

use crate::schema::RunxSchema;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
pub enum BrowserViewSchema {
    #[serde(rename = "runx.browser_view.v1")]
    V1,
}

/// `runx://runs/{workspace}/{run}/browser`, read with `?after=<frame>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.browser_view.v1")]
pub struct BrowserView {
    pub schema: BrowserViewSchema,
    /// The run whose browser it is.
    pub run: String,
    /// Whether a browser executor holds a tab for the run.
    pub live: bool,
    /// The tab's frame, when it's live: the newest after the one the reader
    /// had, or that one again, without its image, when the tab hasn't
    /// repainted within the time a call is answered in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab: Option<BrowserTab>,
}

/// One frame of a run's tab.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct BrowserTab {
    pub url: String,
    pub title: String,
    /// Counts the tab's repaints since its view was first read.
    pub frame: u64,
    /// The frame as JPEG, base64; absent when it's the frame the reader had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// The tab's size in CSS pixels, which input's fractions are of.
    pub width: f64,
    pub height: f64,
}
