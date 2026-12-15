//! External workers (RFC-033): programs an operator runs beside the server,
//! which call it for work it does not do itself.

use std::str::FromStr;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::env::{parse_bool_env, parse_env};

/// What an acquired release becomes, chosen by the approver per job.
///
/// The vocabulary is small and fixed so that every worker reads the same
/// four names. `source` keeps what was downloaded; `flac` keeps lossless
/// sources; `mp3-320` and `opus-160` transcode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "kebab-case")]
#[allow(non_camel_case_types)]
pub enum AcquisitionQuality {
    /// Keep the downloaded format.
    Source,
    /// Lossless, whatever the source was.
    Flac,
    #[serde(rename = "mp3-320")]
    Mp3_320,
    /// The deployment default.
    #[default]
    #[serde(rename = "opus-160")]
    Opus_160,
}

impl AcquisitionQuality {
    pub const ALL: [Self; 4] = [Self::Source, Self::Flac, Self::Mp3_320, Self::Opus_160];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Flac => "flac",
            Self::Mp3_320 => "mp3-320",
            Self::Opus_160 => "opus-160",
        }
    }
}

impl FromStr for AcquisitionQuality {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim() {
            "source" => Ok(Self::Source),
            "flac" => Ok(Self::Flac),
            "mp3-320" => Ok(Self::Mp3_320),
            "opus-160" => Ok(Self::Opus_160),
            other => Err(format!(
                "invalid acquisition quality {other:?}: expected source, flac, mp3-320 or opus-160"
            )),
        }
    }
}

/// The worker contract.
///
/// **Off by default, and an upgrade leaves it off** (RFC-033 decision 10).
/// Off, the routes a worker calls are not mounted, so they answer the JSON
/// `404` of an unknown path. The registry an administrator keeps stays
/// readable and editable either way: registering a worker before turning the
/// contract on is preparing it, and lets nothing in.
#[derive(Debug, Clone, Copy)]
pub struct WorkerSettings {
    /// `WAVEFLOW_WORKERS`, off by default.
    pub enabled: bool,
    /// `WAVEFLOW_ACQUISITION_QUALITY`: what a release job becomes when its
    /// approver does not choose another quality. `opus-160` by default.
    pub default_acquisition_quality: AcquisitionQuality,
}

impl WorkerSettings {
    /// The contract switched off — what a server that is merely upgraded runs.
    pub fn off() -> Self {
        Self {
            enabled: false,
            default_acquisition_quality: AcquisitionQuality::Opus_160,
        }
    }
}

/// Reads the worker settings.
pub(super) fn parse_worker_settings() -> anyhow::Result<WorkerSettings> {
    Ok(WorkerSettings {
        enabled: parse_bool_env("WAVEFLOW_WORKERS", WorkerSettings::off().enabled)?,
        default_acquisition_quality: parse_env(
            "WAVEFLOW_ACQUISITION_QUALITY",
            WorkerSettings::off().default_acquisition_quality.as_str(),
        )?,
    })
}
