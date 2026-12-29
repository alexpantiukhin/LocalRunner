use thiserror::Error;

/// Failure while reading or resolving profiles.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProfileError {
    /// The file as a whole cannot be read: invalid TOML or a snippet that uses a snippet.
    #[error("profiles.toml: {0}")]
    Syntax(String),
    /// A profile field is missing or has a wrong value.
    #[error("profile `{profile}`, field `{field}`: {reason}")]
    Invalid {
        /// Profile name.
        profile: String,
        /// Field path inside the profile.
        field: String,
        /// What is wrong.
        reason: String,
    },
    /// Submit arguments do not fit the profile declarations.
    #[error("arguments: {0}")]
    Args(String),
    /// The profile does not support the requested platform.
    #[error("profile `{profile}` does not support platform `{platform}`: it lists {listed}")]
    UnsupportedPlatform {
        /// Profile name.
        profile: String,
        /// Requested platform.
        platform: String,
        /// The platforms the profile lists, comma separated.
        listed: String,
    },
}

impl ProfileError {
    pub(crate) fn invalid(profile: &str, field: &str, reason: impl Into<String>) -> Self {
        ProfileError::Invalid {
            profile: profile.to_string(),
            field: field.to_string(),
            reason: reason.into(),
        }
    }
}
