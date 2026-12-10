//! Configuration shared by every ArchiveBot component (pubsub channel names).
//!
//! The defaults are compiled in from `config/shared_config.yml`.  Set
//! `ARCHIVEBOT_SHARED_CONFIG` to the path of a YAML file with the same shape
//! to override them at run time.

use std::sync::OnceLock;

use serde::Deserialize;

const DEFAULT_CONFIG: &str = include_str!("../../../config/shared_config.yml");

#[derive(Debug, Clone, Deserialize)]
pub struct SharedConfig {
    pub channels: Channels,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Channels {
    /// The pubsub channel through which the pipeline sends log updates.
    pub log: String,
    /// The pubsub channel for pipeline updates.
    pub pipeline: String,
    /// Prefix of each job's own settings channel.
    pub job_prefix: String,
}

impl SharedConfig {
    pub fn parse(yaml: &str) -> anyhow::Result<Self> {
        Ok(serde_yaml::from_str(yaml)?)
    }

    pub fn load() -> anyhow::Result<Self> {
        match std::env::var_os("ARCHIVEBOT_SHARED_CONFIG") {
            Some(path) => Self::parse(&std::fs::read_to_string(path)?),
            None => Self::parse(DEFAULT_CONFIG),
        }
    }

    /// The process-wide configuration.  Panics if an override file is unreadable.
    pub fn get() -> &'static SharedConfig {
        static CONFIG: OnceLock<SharedConfig> = OnceLock::new();
        CONFIG.get_or_init(|| Self::load().expect("unable to load ArchiveBot shared config"))
    }

    pub fn log_channel(&self) -> &str {
        &self.channels.log
    }

    pub fn pipeline_channel(&self) -> &str {
        &self.channels.pipeline
    }

    pub fn job_channel(&self, ident: &str) -> String {
        format!("{}{}", self.channels.job_prefix, ident)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_parses() {
        let c = SharedConfig::parse(DEFAULT_CONFIG).unwrap();
        assert_eq!(c.log_channel(), "updates");
        assert_eq!(c.pipeline_channel(), "archivebot:pipeline_updates");
        assert_eq!(c.job_channel("abc"), "archivebot:job:abc");
    }
}
