//! Private messages between the session plugin service and the Shell bar.

use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Item {
    pub id: u64,
    pub group: Group,
    pub text: String,
    pub icon: Option<String>,
    pub tooltip: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Click {
    pub id: u64,
    pub button: u32,
}

pub fn directory(runtime: &Path, display: &OsStr) -> PathBuf {
    runtime
        .join("knave")
        .join(format!("plugins-{}", display.to_string_lossy()))
}
