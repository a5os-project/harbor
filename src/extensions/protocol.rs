//! Data passed between the browser and the out-of-process provider.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Query {
    Inspect,
    Properties,
    Metadata,
    Menu {
        background: bool,
        activate: Option<Vec<String>>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub query: Query,
    pub uris: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Item {
    pub path: Vec<String>,
    pub label: String,
    pub icon: String,
    pub enabled: bool,
    pub children: Vec<Item>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Metadata {
    pub attributes: BTreeMap<String, String>,
    pub emblems: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ColumnSpec {
    pub label: String,
    pub attribute: String,
    pub description: String,
    pub visible: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Response {
    pub items: Vec<Item>,
    pub properties: Vec<(String, Vec<(String, String)>)>,
    pub columns: Vec<ColumnSpec>,
    pub metadata: BTreeMap<String, Metadata>,
    pub has_info: bool,
    pub has_menu: bool,
    pub has_properties: bool,
}
