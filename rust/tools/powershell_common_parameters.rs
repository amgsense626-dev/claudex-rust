//! Port of `src/tools/PowerShellTool/commonParameters.ts` (27 lines) — the
//! PowerShell Common Parameters available on every `[CmdletBinding()]` cmdlet.
//!
//! Legacy stores them lowercase WITH the leading dash and expects callers to
//! have lowercased their input (`commonParameters.ts:9`). Shared by
//! pathValidation and readOnlyValidation to break an import cycle; the
//! PowerShell siblings of both are separate lanes, so these constants live on
//! their own.
//!
//! Corpus: `.tmp-ps-security-probe` captured `COMMON_SWITCHES`,
//! `COMMON_VALUE_PARAMS` and the derived `COMMON_PARAMETERS` set verbatim.
#![allow(dead_code)] // wired by the PowerShell validation lanes; exercised by tests.

/// `COMMON_SWITCHES` (`commonParameters.ts:12`) — order-preserving.
pub const COMMON_SWITCHES: &[&str] = &["-verbose", "-debug"];

/// `COMMON_VALUE_PARAMS` (`commonParameters.ts:14`) — order-preserving.
pub const COMMON_VALUE_PARAMS: &[&str] = &[
    "-erroraction",
    "-warningaction",
    "-informationaction",
    "-progressaction",
    "-errorvariable",
    "-warningvariable",
    "-informationvariable",
    "-outvariable",
    "-outbuffer",
    "-pipelinevariable",
];

/// `COMMON_PARAMETERS` (`commonParameters.ts:27`) — the union as a set. A
/// `Set` iteration order is insertion order in JS, but the legacy consumers
/// only test membership, so the lookup order here is irrelevant.
pub fn common_parameters() -> Vec<&'static str> {
    COMMON_SWITCHES
        .iter()
        .chain(COMMON_VALUE_PARAMS.iter())
        .copied()
        .collect()
}

/// `COMMON_PARAMETERS.has(name)` — the caller passes a lowered, dash-prefixed
/// parameter name.
pub fn is_common_parameter(lower_name: &str) -> bool {
    COMMON_SWITCHES.contains(&lower_name) || COMMON_VALUE_PARAMS.contains(&lower_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_legacy_membership() {
        // Captured from `bun .tmp-ps-security-probe/probe.ts` helper row
        // `commonParamList`.
        let legacy: &[&str] = &[
            "-verbose",
            "-debug",
            "-erroraction",
            "-warningaction",
            "-informationaction",
            "-progressaction",
            "-errorvariable",
            "-warningvariable",
            "-informationvariable",
            "-outvariable",
            "-outbuffer",
            "-pipelinevariable",
        ];
        let set = common_parameters();
        assert_eq!(set.len(), 12);
        for name in legacy {
            assert!(is_common_parameter(name), "{name} should be common");
        }
        // Sizes agree: no accidental duplicates in the legacy union.
        assert_eq!(
            set.iter().collect::<std::collections::HashSet<_>>().len(),
            legacy.len()
        );
    }

    #[test]
    fn non_members_are_not_common() {
        for name in [
            "verbose",
            "-path",
            "-recurse",
            "-confirm",
            "-whatif",
            "",
            "-verbose ",
            "-Verbose",
        ] {
            assert!(!is_common_parameter(name), "{name} should not be common");
        }
    }
}
