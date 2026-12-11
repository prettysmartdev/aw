//! Which aw a manifest or a component needs: `requires = ">=0.2"`.

/// This aw's version. Every host crate shares the workspace version.
pub const AW_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Why a `requires` value does not let this aw go on.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RequiresError {
    /// The value is not a version requirement.
    #[error("`requires = \"{requires}\"` is not a version requirement: {message}")]
    Invalid {
        /// The value as written.
        requires: String,
        /// What is wrong with it.
        message: String,
    },
    /// This aw is not a version the requirement allows.
    #[error("it needs aw {requires}, and this is aw {AW_VERSION}")]
    Unmet {
        /// The requirement as written.
        requires: String,
    },
}

/// Checks a `requires` value, such as `>=0.2` or `>=0.2, <0.4`, against
/// this aw's version.
pub fn check_requires(requires: &str) -> Result<(), RequiresError> {
    check_against(requires, AW_VERSION)
}

fn check_against(requires: &str, running: &str) -> Result<(), RequiresError> {
    let requirement = semver::VersionReq::parse(requires).map_err(|error| RequiresError::Invalid {
        requires: requires.to_string(),
        message: error.to_string(),
    })?;
    let running = semver::Version::parse(running).map_err(|error| RequiresError::Invalid {
        requires: requires.to_string(),
        message: error.to_string(),
    })?;
    if requirement.matches(&running) {
        Ok(())
    } else {
        Err(RequiresError::Unmet {
            requires: requires.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requirements_are_checked_against_the_version() {
        assert_eq!(check_against(">=0.1", "0.1.0"), Ok(()));
        assert_eq!(check_against(">=0.1, <0.3", "0.2.5"), Ok(()));
        assert_eq!(
            check_against(">=0.2", "0.1.0"),
            Err(RequiresError::Unmet {
                requires: ">=0.2".into()
            })
        );
        assert!(matches!(
            check_against("soon", "0.1.0"),
            Err(RequiresError::Invalid { .. })
        ));
        assert_eq!(check_requires(&format!("={AW_VERSION}")), Ok(()));
    }

    #[test]
    fn unmet_requirements_name_both_versions() {
        let error = check_against(">=9", "0.1.0").unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("it needs aw >=9, and this is aw {AW_VERSION}")
        );
    }
}
