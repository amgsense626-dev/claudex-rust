//! Port of `src/tools/PowerShellTool/readOnlyValidation.ts` (1713 lines) — the
//! cmdlet allowlist behind `PowerShellTool.isReadOnly` and the read-only
//! auto-allow at `powershellPermissions.ts:1322`.
//!
//! Legacy sources (the TypeScript tree is the behavioural spec):
//!
//! * `src/tools/PowerShellTool/readOnlyValidation.ts` — `CMDLET_ALLOWLIST`,
//!   `argLeaksValue`, `resolveToCanonical`, `isCwdChangingCmdlet`,
//!   `isSafeOutputCommand`, `isAllowlistedPipelineTail`,
//!   `isProvablySafeStatement`, `hasSyncSecurityConcerns`, `isReadOnlyCommand`,
//!   `isAllowlistedCommand`, and the git/gh/docker/dotnet external checkers.
//! * `src/tools/PowerShellTool/commonParameters.ts` —
//!   [`super::powershell_common_parameters`].
//! * `src/utils/powershell/parser.ts` — the AST value layer, `COMMON_ALIASES`,
//!   `deriveSecurityFlags`, `getPipelineSegments`, `isPowerShellParameter` and
//!   `isNullRedirectionTarget`, ported in [`super::powershell_ast`].
//! * `src/utils/shell/readOnlyCommandValidation.ts` — the *shared*
//!   `validateFlags` engine (already ported as
//!   [`super::readonly_validation::validate_flags`], whose
//!   [`CommandConfig`](super::readonly_validation::CommandConfig) reproduces
//!   the legacy `Record<string, FlagArgType>` last-wins lookup) plus the
//!   GIT/GH/DOCKER per-command tables. Those tables are module-private in the
//!   bash port, so their PowerShell-consumed subset lives in
//!   [`super::powershell_shared_commands`] — see that file for the de-dup note.
//!
//! ## The AST parser is a process seam, not a pure port
//!
//! Legacy's `parsePowerShellCommand` (`parser.ts:1136`) spawns
//! `pwsh`/`powershell` and runs `PARSE_SCRIPT_BODY` (`parser.ts:315`) — a
//! ~300-line embedded PowerShell script that walks the native .NET AST and
//! emits JSON. Spawning a shell from inside a *permission validator* is exactly
//! what this suite's rules forbid in tests, and the value layer is already
//! ported, so everything here is a pure function over an injected [`PsParsed`]:
//!
//! * production supplies the parsed AST — [`is_read_only_command`] takes it as
//!   an argument precisely because legacy's parser is async while
//!   `PowerShellTool.isReadOnly` is **sync** and therefore calls
//!   `isReadOnlyCommand(command)` with NO AST (`PowerShellTool.tsx:300-315`),
//!   which is legacy's own documented limitation (no AST ⇒ no pipeline split ⇒
//!   always `false`). Reproduced by [`is_read_only_command`] with `parsed: None`.
//! * tests and the differential corpus build the AST from JSON captured from
//!   the real parser — see [`super::powershell_readonly_corpus`].
//!
//! ## Faithfulness notes
//!
//! * `CMDLET_ALLOWLIST` is keyed on the lowercase canonical cmdlet name
//!   (`:129`); `lookup_allowlist` (`:1088`) tries the direct key, then
//!   `resolveToCanonical`. A `HashMap` also gives the `Object.create(null)`
//!   prototype-pollution defence for free (`:124-127`): `constructor` and
//!   `__proto__` are misses, not inherited hits.
//! * `argLeaksValue` (`:76-115`) and the inline argument-type loop of
//!   `isAllowlistedCommand` (`:1380-1427`) are two copies of one algorithm in
//!   legacy, differing in a single respect — a missing `elementTypes` is
//!   *ignored* by the former and a *rejection* by the latter. Both are
//!   [`arg_leaks_value_with`] with that difference as `missing_types_is_leak`.
//! * `hasSyncSecurityConcerns` uses a lookbehind (`/(?<!:)\/\//` at `:1149`)
//!   the `regex` crate cannot express; [`has_double_slash_not_after_colon`]
//!   hand-rolls the identical semantics ("a `//` at index 0, or preceded by a
//!   character that is not `:`").
//! * Legacy's `isAllowlistedCommand` also tests `config.regex` (`:1341`). No
//!   `CMDLET_ALLOWLIST` entry carries one — verified against the live object
//!   (`.tmp-ps-val-probe/tables.json`, `regex=0` on all 85 rows) — so the port
//!   omits the field rather than inventing one.
//! * `char_len` counts `chars()` where legacy counts UTF-16 code units
//!   (`.length`). They differ only for astral characters in a flag token,
//!   which cannot appear in the `-[lL]` bundle shapes these checks examine.
//!
//! ## What is actually wired into production
//!
//! [`is_read_only_command`] is the live gate (`permissions.rs:3868-3874` ->
//! `tools::powershell_read_only_auto_allow` -> this function), and it wires the
//! two step-5 helpers so that seam is no longer test-only:
//!
//! * [`is_provably_safe_statement`] is the per-statement shape gate of legacy's
//!   step-5 loop (`powershellPermissions.ts:1527`) and of its fail-closed
//!   second-half sweep (`:1593-1597`): every statement must be a `PipelineAst`
//!   of `CommandAst` elements before any allowlist check runs.
//! * [`is_allowlisted_pipeline_tail`] is tried before the full allowlist arm in
//!   the pipeline-tail loop, matching the helper's documented callers
//!   (`readOnlyValidation.ts:924-927`, `modeValidation.ts:329`, `:374`). It is a
//!   strict subset of [`is_allowlisted_command`] — the same 11 names keyed on
//!   the canonical name, then `isAllowlistedCommand`'s own `argLeaksValue` and
//!   flag validation — so the extra arm cannot widen the answer.
//!
//! Ordering caveat, measured against the TypeScript: legacy's step-4.5 allow is
//! returned by the reduce (`powershellPermissions.ts:1365-1368`) *before* the
//! step-5 loop runs, so wiring the shape gate changes exactly one decision: the
//! synthetic "shape C" where a `PipelineAst` element is not a `CommandAst` but
//! its text is an allowlist key. Legacy's step 4.5 alone would allow it; the
//! step-5 gate would push it for approval. A faithful host parse cannot produce
//! the shape — a probe of 1,720 whitespace-free expression spellings of all 86
//! allowlist/safe-output names found none — so no reachable command changes and
//! the direction is fail-closed (reject), never a widening. The 145-case
//! corpus replay (`is_read_only_command_replays_every_captured_case`) still
//! matches legacy on every captured command. Full analysis of the original gap:
//! `docs/rust-rewrite/SWARM_RESULTS/lane_PSSAFE.md`.
use super::powershell_ast::{
    CommandElementType, PipelineElementType, PsCommandElement, PsParsed, PsStatement,
    StatementType, derive_security_flags, get_pipeline_segments, is_null_redirection_target,
    is_power_shell_parameter, resolve_alias,
};
use super::powershell_common_parameters::is_common_parameter;
use super::powershell_shared_commands::{EXTERNAL_READONLY_COMMANDS, shared_command_config};
use super::readonly_validation::CommandConfig;
use super::readonly_validation::{DangerousCallback, ValidateFlagsOptions, validate_flags};
use regex::Regex;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Compile-once cache for this module's fixed regexes — same shape as
/// `readonly_validation::cached_regex`; patterns are `&'static str` literals.
fn cached_regex(pattern: &'static str) -> &'static Regex {
    static CACHE: OnceLock<Mutex<HashMap<&'static str, &'static Regex>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(existing) = guard.get(pattern) {
        return existing;
    }
    let compiled: &'static Regex = Box::leak(Box::new(
        Regex::new(pattern).expect("static regex must compile"),
    ));
    guard.insert(pattern, compiled);
    compiled
}

fn char_len(text: &str) -> usize {
    text.chars().count()
}

// ============================================================================
// `CMDLET_ALLOWLIST` (`:129-882`)
// ============================================================================

/// Which `additionalCommandIsDangerousCallback` an entry carries. Legacy stores
/// closures; naming them keeps the table a plain data structure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmdletCallback {
    /// `argLeaksValue` — the 14 display/transformer cmdlets (`:485`-`:577`).
    ArgLeaksValue,
    /// `ipconfig`'s positional rejection (`:705-712`).
    Ipconfig,
    /// `hostname`'s positional rejection (`:749-755`).
    Hostname,
    /// `route`'s verb-position check (`:777-791`).
    Route,
}

/// One `CMDLET_ALLOWLIST` entry. `safe_flags` keeps legacy's exact spelling
/// (mixed case, dash-prefixed) because the comparison at `:1506-1508` lowercases
/// both sides rather than the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CmdletConfig {
    pub safe_flags: &'static [&'static str],
    /// `allowAllFlags` — the tool's whole flag surface is read-only.
    pub allow_all_flags: bool,
    pub callback: Option<CmdletCallback>,
}

impl CmdletConfig {
    /// `safeFlags: [...]` — flags must be explicitly allowlisted.
    const fn flags(safe_flags: &'static [&'static str]) -> Self {
        Self {
            safe_flags,
            allow_all_flags: false,
            callback: None,
        }
    }
    /// `allowAllFlags: true` (`:1450`).
    const fn all_flags() -> Self {
        Self {
            safe_flags: &[],
            allow_all_flags: true,
            callback: None,
        }
    }
    const fn leaking(safe_flags: &'static [&'static str]) -> Self {
        Self {
            safe_flags,
            allow_all_flags: false,
            callback: Some(CmdletCallback::ArgLeaksValue),
        }
    }
    const fn all_flags_leaking() -> Self {
        Self {
            safe_flags: &[],
            allow_all_flags: true,
            callback: Some(CmdletCallback::ArgLeaksValue),
        }
    }
    /// The marker entries (`git`, `gh`, `docker`, `dotnet`) whose real check is
    /// `isExternalCommandSafe` (`:1432-1439`).
    const fn external() -> Self {
        Self {
            safe_flags: &[],
            allow_all_flags: false,
            callback: None,
        }
    }
}

/// The whole table in legacy literal order. Order is inert here (unlike bash's
/// `getCommandAllowlist`, which is scanned): `lookup_allowlist` is a key
/// lookup.
pub fn cmdlet_allowlist() -> &'static HashMap<&'static str, CmdletConfig> {
    static TABLE: OnceLock<HashMap<&'static str, CmdletConfig>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let entries: &[(&str, CmdletConfig)] = &[
            // ---- Filesystem (read-only) — `:135-201`
            (
                "get-childitem",
                CmdletConfig::flags(&[
                    "-Path",
                    "-LiteralPath",
                    "-Filter",
                    "-Include",
                    "-Exclude",
                    "-Recurse",
                    "-Depth",
                    "-Name",
                    "-Force",
                    "-Attributes",
                    "-Directory",
                    "-File",
                    "-Hidden",
                    "-ReadOnly",
                    "-System",
                ]),
            ),
            (
                "get-content",
                CmdletConfig::flags(&[
                    "-Path",
                    "-LiteralPath",
                    "-TotalCount",
                    "-Head",
                    "-Tail",
                    "-Raw",
                    "-Encoding",
                    "-Delimiter",
                    "-ReadCount",
                ]),
            ),
            (
                "get-item",
                CmdletConfig::flags(&["-Path", "-LiteralPath", "-Force", "-Stream"]),
            ),
            (
                "get-itemproperty",
                CmdletConfig::flags(&["-Path", "-LiteralPath", "-Name"]),
            ),
            (
                "test-path",
                CmdletConfig::flags(&[
                    "-Path",
                    "-LiteralPath",
                    "-PathType",
                    "-Filter",
                    "-Include",
                    "-Exclude",
                    "-IsValid",
                    "-NewerThan",
                    "-OlderThan",
                ]),
            ),
            (
                "resolve-path",
                CmdletConfig::flags(&["-Path", "-LiteralPath", "-Relative"]),
            ),
            (
                "get-filehash",
                CmdletConfig::flags(&["-Path", "-LiteralPath", "-Algorithm", "-InputStream"]),
            ),
            (
                "get-acl",
                CmdletConfig::flags(&[
                    "-Path",
                    "-LiteralPath",
                    "-Audit",
                    "-Filter",
                    "-Include",
                    "-Exclude",
                ]),
            ),
            // ---- Navigation (`:206-214`) — read-only: they move the cwd, and
            // the compound guard below handles the stale-resolution hazard.
            (
                "set-location",
                CmdletConfig::flags(&["-Path", "-LiteralPath", "-PassThru", "-StackName"]),
            ),
            (
                "push-location",
                CmdletConfig::flags(&["-Path", "-LiteralPath", "-PassThru", "-StackName"]),
            ),
            (
                "pop-location",
                CmdletConfig::flags(&["-PassThru", "-StackName"]),
            ),
            // ---- Text searching / filtering (`:219-236`)
            (
                "select-string",
                CmdletConfig::flags(&[
                    "-Path",
                    "-LiteralPath",
                    "-Pattern",
                    "-InputObject",
                    "-SimpleMatch",
                    "-CaseSensitive",
                    "-Quiet",
                    "-List",
                    "-NotMatch",
                    "-AllMatches",
                    "-Encoding",
                    "-Context",
                    "-Raw",
                    "-NoEmphasis",
                ]),
            ),
            // ---- Data conversion (`:241-290`)
            (
                "convertto-json",
                CmdletConfig::flags(&[
                    "-InputObject",
                    "-Depth",
                    "-Compress",
                    "-EnumsAsStrings",
                    "-AsArray",
                ]),
            ),
            (
                "convertfrom-json",
                CmdletConfig::flags(&["-InputObject", "-Depth", "-AsHashtable", "-NoEnumerate"]),
            ),
            (
                "convertto-csv",
                CmdletConfig::flags(&[
                    "-InputObject",
                    "-Delimiter",
                    "-NoTypeInformation",
                    "-NoHeader",
                    "-UseQuotes",
                ]),
            ),
            (
                "convertfrom-csv",
                CmdletConfig::flags(&["-InputObject", "-Delimiter", "-Header", "-UseCulture"]),
            ),
            (
                "convertto-xml",
                CmdletConfig::flags(&["-InputObject", "-Depth", "-As", "-NoTypeInformation"]),
            ),
            (
                "convertto-html",
                CmdletConfig::flags(&[
                    "-InputObject",
                    "-Property",
                    "-Head",
                    "-Title",
                    "-Body",
                    "-Pre",
                    "-Post",
                    "-As",
                    "-Fragment",
                ]),
            ),
            (
                "format-hex",
                CmdletConfig::flags(&[
                    "-Path",
                    "-LiteralPath",
                    "-InputObject",
                    "-Encoding",
                    "-Count",
                    "-Offset",
                ]),
            ),
            // ---- Object inspection (`:295-353`). SECURITY: `select-xml` and
            // `test-json` are deliberately ABSENT — XXE via DOCTYPE entities
            // (`:321-326`) and `$ref` URL fetches through a positional -Schema
            // that safeFlags never sees (`:339-343`).
            (
                "get-member",
                CmdletConfig::flags(&[
                    "-InputObject",
                    "-MemberType",
                    "-Name",
                    "-Static",
                    "-View",
                    "-Force",
                ]),
            ),
            (
                "get-unique",
                CmdletConfig::flags(&["-InputObject", "-AsString", "-CaseInsensitive", "-OnType"]),
            ),
            (
                "compare-object",
                CmdletConfig::flags(&[
                    "-ReferenceObject",
                    "-DifferenceObject",
                    "-Property",
                    "-SyncWindow",
                    "-CaseSensitive",
                    "-Culture",
                    "-ExcludeDifferent",
                    "-IncludeEqual",
                    "-PassThru",
                ]),
            ),
            (
                "join-string",
                CmdletConfig::flags(&[
                    "-InputObject",
                    "-Property",
                    "-Separator",
                    "-OutputPrefix",
                    "-OutputSuffix",
                    "-SingleQuote",
                    "-DoubleQuote",
                    "-FormatString",
                ]),
            ),
            (
                "get-random",
                CmdletConfig::flags(&[
                    "-InputObject",
                    "-Minimum",
                    "-Maximum",
                    "-Count",
                    "-SetSeed",
                    "-Shuffle",
                ]),
            ),
            // ---- Path utilities (`:356-384`). `-Resolve` is absent from
            // convert-path/split-path: it touches the filesystem for a path
            // that was never validated.
            (
                "convert-path",
                CmdletConfig::flags(&["-Path", "-LiteralPath"]),
            ),
            (
                "join-path",
                CmdletConfig::flags(&["-Path", "-ChildPath", "-AdditionalChildPath"]),
            ),
            (
                "split-path",
                CmdletConfig::flags(&[
                    "-Path",
                    "-LiteralPath",
                    "-Qualifier",
                    "-NoQualifier",
                    "-Parent",
                    "-Leaf",
                    "-LeafBase",
                    "-Extension",
                    "-IsAbsolute",
                ]),
            ),
            // ---- Additional system info (`:389-400`). SECURITY:
            // `get-clipboard` is deliberately absent — it can print passwords
            // or API keys (`:389-391`).
            ("get-hotfix", CmdletConfig::flags(&["-Id", "-Description"])),
            (
                "get-itempropertyvalue",
                CmdletConfig::flags(&["-Path", "-LiteralPath", "-Name"]),
            ),
            ("get-psprovider", CmdletConfig::flags(&["-PSProvider"])),
            // ---- Process / system info (`:405-475`). SECURITY: `get-command`
            // and `get-help` are deliberately absent — `-Name` is
            // ValueFromPipeline=true, so `'Evil' | Get-Command` reaches module
            // autoload with empty args and no callback fires (`:439-457`).
            (
                "get-process",
                CmdletConfig::flags(&[
                    "-Name",
                    "-Id",
                    "-Module",
                    "-FileVersionInfo",
                    "-IncludeUserName",
                ]),
            ),
            (
                "get-service",
                CmdletConfig::flags(&[
                    "-Name",
                    "-DisplayName",
                    "-DependentServices",
                    "-RequiredServices",
                    "-Include",
                    "-Exclude",
                ]),
            ),
            ("get-computerinfo", CmdletConfig::all_flags()),
            ("get-host", CmdletConfig::all_flags()),
            (
                "get-date",
                CmdletConfig::flags(&["-Date", "-Format", "-UFormat", "-DisplayHint", "-AsUTC"]),
            ),
            (
                "get-location",
                CmdletConfig::flags(&["-PSProvider", "-PSDrive", "-Stack", "-StackName"]),
            ),
            (
                "get-psdrive",
                CmdletConfig::flags(&["-Name", "-PSProvider", "-Scope"]),
            ),
            (
                "get-module",
                CmdletConfig::flags(&[
                    "-Name",
                    "-ListAvailable",
                    "-All",
                    "-FullyQualifiedName",
                    "-PSEdition",
                ]),
            ),
            (
                "get-alias",
                CmdletConfig::flags(&["-Name", "-Definition", "-Scope", "-Exclude"]),
            ),
            ("get-history", CmdletConfig::flags(&["-Id", "-Count"])),
            ("get-culture", CmdletConfig::all_flags()),
            ("get-uiculture", CmdletConfig::all_flags()),
            (
                "get-timezone",
                CmdletConfig::flags(&["-Name", "-Id", "-ListAvailable"]),
            ),
            ("get-uptime", CmdletConfig::all_flags()),
            // ---- Output & misc (`:483-578`). Every entry carries
            // `argLeaksValue`: these cmdlets print their args, or leak them
            // through a type-coercion error ("Cannot convert value 'sk-…'").
            (
                "write-output",
                CmdletConfig::leaking(&["-InputObject", "-NoEnumerate"]),
            ),
            (
                "write-host",
                CmdletConfig::leaking(&[
                    "-Object",
                    "-NoNewline",
                    "-Separator",
                    "-ForegroundColor",
                    "-BackgroundColor",
                ]),
            ),
            (
                "start-sleep",
                CmdletConfig::leaking(&["-Seconds", "-Milliseconds", "-Duration"]),
            ),
            ("format-table", CmdletConfig::all_flags_leaking()),
            ("format-list", CmdletConfig::all_flags_leaking()),
            ("format-wide", CmdletConfig::all_flags_leaking()),
            ("format-custom", CmdletConfig::all_flags_leaking()),
            ("measure-object", CmdletConfig::all_flags_leaking()),
            ("select-object", CmdletConfig::all_flags_leaking()),
            ("sort-object", CmdletConfig::all_flags_leaking()),
            ("group-object", CmdletConfig::all_flags_leaking()),
            ("where-object", CmdletConfig::all_flags_leaking()),
            ("out-string", CmdletConfig::all_flags_leaking()),
            ("out-host", CmdletConfig::all_flags_leaking()),
            // ---- Network info (`:583-617`). SECURITY: `get-dnsclientcache`
            // omits -CimSession/-ThrottleLimit — -CimSession is a remote
            // connection (`:611-613`).
            (
                "get-netadapter",
                CmdletConfig::flags(&[
                    "-Name",
                    "-InterfaceDescription",
                    "-InterfaceIndex",
                    "-Physical",
                ]),
            ),
            (
                "get-netipaddress",
                CmdletConfig::flags(&[
                    "-InterfaceIndex",
                    "-InterfaceAlias",
                    "-AddressFamily",
                    "-Type",
                ]),
            ),
            (
                "get-netipconfiguration",
                CmdletConfig::flags(&["-InterfaceIndex", "-InterfaceAlias", "-Detailed", "-All"]),
            ),
            (
                "get-netroute",
                CmdletConfig::flags(&[
                    "-InterfaceIndex",
                    "-InterfaceAlias",
                    "-AddressFamily",
                    "-DestinationPrefix",
                ]),
            ),
            (
                "get-dnsclientcache",
                CmdletConfig::flags(&["-Entry", "-Name", "-Type", "-Status", "-Section", "-Data"]),
            ),
            (
                "get-dnsclient",
                CmdletConfig::flags(&["-InterfaceIndex", "-InterfaceAlias"]),
            ),
            // ---- Event log (`:622-656`). SECURITY: `get-winevent` omits
            // -FilterXml/-FilterHashtable (XXE) and -ComputerName/-Credential.
            (
                "get-eventlog",
                CmdletConfig::flags(&[
                    "-LogName",
                    "-Newest",
                    "-After",
                    "-Before",
                    "-EntryType",
                    "-Index",
                    "-InstanceId",
                    "-Message",
                    "-Source",
                    "-UserName",
                    "-AsBaseObject",
                    "-List",
                ]),
            ),
            (
                "get-winevent",
                CmdletConfig::flags(&[
                    "-LogName",
                    "-ListLog",
                    "-ListProvider",
                    "-ProviderName",
                    "-Path",
                    "-MaxEvents",
                    "-FilterXPath",
                    "-Force",
                    "-Oldest",
                ]),
            ),
            // ---- WMI/CIM (`:660-678`). SECURITY: `get-wmiobject` and
            // `get-ciminstance` are deliberately absent — Win32_PingStatus sends
            // ICMP when enumerated, and -ComputerName/-CimSession reach the
            // network. `get-cimclass` stays (class metadata only).
            (
                "get-cimclass",
                CmdletConfig::flags(&[
                    "-ClassName",
                    "-Namespace",
                    "-MethodName",
                    "-PropertyName",
                    "-QualifierName",
                ]),
            ),
            // ---- External commands: marker entries, checked by
            // `is_external_command_safe`.
            ("git", CmdletConfig::external()),
            ("gh", CmdletConfig::external()),
            ("docker", CmdletConfig::external()),
            // ---- Windows system commands (`:698-803`).
            (
                "ipconfig",
                CmdletConfig {
                    safe_flags: &["/all", "/displaydns", "/allcompartments"],
                    allow_all_flags: false,
                    callback: Some(CmdletCallback::Ipconfig),
                },
            ),
            (
                "netstat",
                CmdletConfig::flags(&[
                    "-a", "-b", "-e", "-f", "-n", "-o", "-p", "-q", "-r", "-s", "-t", "-x", "-y",
                ]),
            ),
            ("systeminfo", CmdletConfig::flags(&["/FO", "/NH"])),
            (
                "tasklist",
                CmdletConfig::flags(&["/M", "/SVC", "/V", "/FI", "/FO", "/NH"]),
            ),
            // `where.exe` is only reachable through `SAFE_EXTERNAL_EXES`;
            // every flag is read-only (/R /F /T /Q), bash's `which` equivalent.
            ("where.exe", CmdletConfig::all_flags()),
            (
                "hostname",
                CmdletConfig {
                    safe_flags: &["-a", "-d", "-f", "-i", "-I", "-s", "-y", "-A"],
                    allow_all_flags: false,
                    callback: Some(CmdletCallback::Hostname),
                },
            ),
            (
                "whoami",
                CmdletConfig::flags(&[
                    "/user", "/groups", "/claims", "/priv", "/logonid", "/all", "/fo", "/nh",
                ]),
            ),
            ("ver", CmdletConfig::all_flags()),
            ("arp", CmdletConfig::flags(&["-a", "-g", "-v", "-N"])),
            (
                "route",
                CmdletConfig {
                    safe_flags: &["print", "PRINT", "-4", "-6"],
                    allow_all_flags: false,
                    callback: Some(CmdletCallback::Route),
                },
            ),
            // SECURITY: `netsh` is deliberately absent — three rounds of
            // denylist gaps proved its grammar too complex to allowlist
            // (`:793-800`).
            ("getmac", CmdletConfig::flags(&["/FO", "/NH", "/V"])),
            // ---- Cross-platform CLI tools (`:805-880`). SECURITY: `file`
            // omits -C/--compile/-m/--magic-file (compiles a magic DB and
            // WRITES); `man`/`help` are absent with `get-help`.
            (
                "file",
                CmdletConfig::flags(&[
                    "-b",
                    "--brief",
                    "-i",
                    "--mime",
                    "-L",
                    "--dereference",
                    "--mime-type",
                    "--mime-encoding",
                    "-z",
                    "--uncompress",
                    "-p",
                    "--preserve-date",
                    "-k",
                    "--keep-going",
                    "-r",
                    "--raw",
                    "-v",
                    "--version",
                    "-0",
                    "--print0",
                    "-s",
                    "--special-files",
                    "-l",
                    "-F",
                    "--separator",
                    "-e",
                    "-P",
                    "-N",
                    "--no-pad",
                    "-E",
                    "--extension",
                ]),
            ),
            ("tree", CmdletConfig::flags(&["/F", "/A", "/Q", "/L"])),
            (
                "findstr",
                CmdletConfig::flags(&[
                    "/B", "/E", "/L", "/R", "/S", "/I", "/X", "/V", "/N", "/M", "/O", "/P", "/C",
                    "/G", "/D", "/A",
                ]),
            ),
            ("dotnet", CmdletConfig::external()),
        ];
        entries.iter().copied().collect()
    })
}

/// `lookupAllowlist` (`:1088-1101`) — direct lowercase hit, then the canonical
/// alias target.
pub fn lookup_allowlist(name: &str) -> Option<CmdletConfig> {
    let lower = name.to_lowercase();
    let table = cmdlet_allowlist();
    if let Some(direct) = table.get(lower.as_str()) {
        return Some(*direct);
    }
    let canonical = resolve_to_canonical(&lower);
    if canonical != lower {
        return table.get(canonical.as_str()).copied();
    }
    None
}

// ============================================================================
// Module-private name sets (`:888-964`)
// ============================================================================

/// `SAFE_OUTPUT_CMDLETS` (`:888-917`). After the security review only
/// `out-null` survives: it discards everything and takes no `-InputObject`.
/// `write-output`, the `Format-*`/`*-Object` transformers and `Out-String`/
/// `Out-Host` all moved to `CMDLET_ALLOWLIST` behind `argLeaksValue`, because
/// `isSafeOutputCommand` is a NAME-ONLY check and a hashtable arg
/// (`@{N='x';E={…}}`) would otherwise auto-allow on the tail shortcut.
pub const SAFE_OUTPUT_CMDLETS: &[&str] = &["out-null"];

/// `PIPELINE_TAIL_CMDLETS` (`:931-943`) — the migrated transformers, i.e. the
/// names `is_allowlisted_pipeline_tail` accepts.
pub const PIPELINE_TAIL_CMDLETS: &[&str] = &[
    "format-table",
    "format-list",
    "format-wide",
    "format-custom",
    "measure-object",
    "select-object",
    "sort-object",
    "group-object",
    "where-object",
    "out-string",
    "out-host",
];

/// `SAFE_EXTERNAL_EXES` (`:964`) — the only `nameType: 'application'` names
/// allowed past the gate in [`is_allowlisted_command`].
pub const SAFE_EXTERNAL_EXES: &[&str] = &["where.exe"];

/// `DOTNET_READ_ONLY_FLAGS` (`:32-37`).
pub const DOTNET_READ_ONLY_FLAGS: &[&str] =
    &["--version", "--info", "--list-runtimes", "--list-sdks"];

// ============================================================================
// Name canonicalisation (`:973-1041`)
// ============================================================================

/// `WINDOWS_PATHEXT = /\.(exe|cmd|bat|com)$/` (`:973`). `.ps1` is deliberately
/// excluded: a `git.ps1` is not the git binary and does not fire git's hooks.
fn strip_pathext(lower: &str) -> String {
    for suffix in [".exe", ".cmd", ".bat", ".com"] {
        if let Some(stripped) = lower.strip_suffix(suffix) {
            return stripped.to_string();
        }
    }
    lower.to_string()
}

/// `resolveToCanonical` (`:984-996`).
///
/// PATHEXT is stripped only for path-free names — `scripts\git.exe` runs a
/// local file, not the PATH-resolved git the guards protect. Alias resolution
/// is single-hop (`md` → `new-item`, never `md` → `mkdir` → `new-item`).
pub fn resolve_to_canonical(name: &str) -> String {
    let lower = name.to_lowercase();
    let stripped = if !lower.contains('\\') && !lower.contains('/') {
        strip_pathext(&lower)
    } else {
        lower.clone()
    };
    if let Some(alias) = resolve_alias(&stripped) {
        return alias;
    }
    stripped
}

/// `isCwdChangingCmdlet` (`:1017-1033`) — "alters the path-resolution
/// namespace": the location cmdlets, plus `New-PSDrive` (a drive maps to an
/// arbitrary root, so `p:/foo` cannot be validated). Aliases `ndr`/`mount` are
/// Windows-only, because on POSIX `mount` is mount(8).
pub fn is_cwd_changing_cmdlet(name: &str, platform_windows: bool) -> bool {
    let canonical = resolve_to_canonical(name);
    if canonical == "set-location"
        || canonical == "push-location"
        || canonical == "pop-location"
        || canonical == "new-psdrive"
    {
        return true;
    }
    platform_windows && (canonical == "ndr" || canonical == "mount")
}

/// `isSafeOutputCommand` (`:1038-1041`) — a NAME-ONLY check; callers must
/// require zero args before trusting it (see [`is_read_only_command`]).
pub fn is_safe_output_command(name: &str) -> bool {
    let canonical = resolve_to_canonical(name);
    SAFE_OUTPUT_CMDLETS.contains(&canonical.as_str())
}

// ============================================================================
// `argLeaksValue` (`:76-115`) and the inline copy at `:1380-1427`
// ============================================================================

/// `/[$(@{[]/` — the metacharacters that mark a non-static argument extent:
/// `$` variable, `(` paren/subexpression, `@` hash/array subexpression,
/// `{` script block, `[` type literal / static method.
fn has_leak_marker(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, '$' | '(' | '@' | '{' | '['))
}

/// The shared body of the two legacy copies. `missing_types_is_leak` selects
/// the one difference between them:
///
/// * `argLeaksValue` reads `element?.elementTypes ?? []` — an absent list is an
///   empty one, so nothing leaks.
/// * `isAllowlistedCommand` fails CLOSED on it (`:1375-1382`: "elementTypes
///   undefined ⇒ fail-closed. The real parser always sets it, so undefined
///   means an untrusted or malformed element") — its caller treats a leak as a
///   rejection, so the port returns `true`.
fn arg_leaks_value_with(element: Option<&PsCommandElement>, missing_types_is_leak: bool) -> bool {
    let Some(element) = element else {
        return false;
    };
    let Some(element_types) = element.element_types.as_ref() else {
        return missing_types_is_leak;
    };
    // elementTypes[0] is the command name; args start at elementTypes[1].
    // `.slice(1)` in the callback, `for (i = 1; …)` inline — the same range.
    for offset in 1..element_types.len() {
        let element_type = element_types[offset];
        let arg = element.args.get(offset - 1).cloned().unwrap_or_default();
        if element_type != CommandElementType::StringConstant
            && element_type != CommandElementType::Parameter
        {
            // ArrayLiteralAst (`Select-Object Name, Id`) also maps to 'Other',
            // and the parse script only fills `children` for
            // CommandParameterAst.Argument, so the extent text is all there is.
            // A bare comma-list of identifiers has no metacharacter; `Name, $x`
            // still rejects on `$`.
            if !has_leak_marker(&arg) {
                continue;
            }
            return true;
        }
        if element_type == CommandElementType::Parameter {
            // A colon-bound parameter (`-Flag:$env:SECRET`) is a SINGLE
            // CommandParameterAst: the Variable is its .Argument child, so the
            // type list says 'Parameter' and the whitelist above passes.
            match element.children_for(offset - 1) {
                // Tree query catches more than the text check does — e.g.
                // `-Name:('payload' > file)` is a ParenExpressionAst.
                Some(children) => {
                    if children
                        .iter()
                        .any(|child| child.r#type != CommandElementType::StringConstant)
                    {
                        return true;
                    }
                }
                // Fallback for parsers that do not populate children.
                None => {
                    if let Some(colon) = arg.find(':')
                        && colon > 0
                        && has_leak_marker(&arg[colon + 1..])
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// `argLeaksValue(_cmd, element)` (`:76`) — the callback form.
pub fn arg_leaks_value(element: Option<&PsCommandElement>) -> bool {
    arg_leaks_value_with(element, false)
}

/// The `isAllowlistedCommand` inline whitelist, whose missing `elementTypes`
/// rejects the command.
fn command_args_leak(cmd: &PsCommandElement) -> bool {
    arg_leaks_value_with(Some(cmd), true)
}

// ============================================================================
// Statement / pipeline-tail predicates (`:1052-1082`)
// ============================================================================

/// `isProvablySafeStatement` (`:1072-1082`) — the fail-closed gate: only a
/// `PipelineAst` whose every element is a `CommandAst` can auto-allow, so new
/// AST types fall through to `false` by construction.
pub fn is_provably_safe_statement(stmt: &PsStatement) -> bool {
    if stmt.statement_type != StatementType::PipelineAst {
        return false;
    }
    // An empty list would vacuously pass the loop below.
    if stmt.commands.is_empty() {
        return false;
    }
    stmt.commands
        .iter()
        .all(|cmd| cmd.element_type == PipelineElementType::CommandAst)
}

/// `isAllowlistedPipelineTail` (`:1052-1061`) — the narrow replacement for the
/// old name-only `isSafeOutputCommand` shortcut at the `checkPermissionMode`
/// and `isReadOnlyCommand` call sites: migrated-transformer name AND its own
/// arg validation. Deliberately does NOT cover the whole allowlist.
pub fn is_allowlisted_pipeline_tail(
    cmd: &PsCommandElement,
    original_command: &str,
    platform_windows: bool,
    user_type_is_ant: bool,
) -> bool {
    let canonical = resolve_to_canonical(&cmd.name);
    if !PIPELINE_TAIL_CMDLETS.contains(&canonical.as_str()) {
        return false;
    }
    is_allowlisted_command(cmd, original_command, platform_windows, user_type_is_ant)
}

// ============================================================================
// `hasSyncSecurityConcerns` (`:1112-1159`)
// ============================================================================

/// `/(?<!:)\/\//` without a lookbehind: a `//` occurrence at index 0, or one
/// preceded by any character other than `:` (so `http://x` is exempt but
/// `a://b` is not — the lookbehind inspects exactly one character).
pub fn has_double_slash_not_after_colon(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    for i in 0..chars.len().saturating_sub(1) {
        if chars[i] == '/' && chars[i + 1] == '/' && (i == 0 || chars[i - 1] != ':') {
            return true;
        }
    }
    false
}

/// `hasSyncSecurityConcerns` (`:1112-1159`) — the sync regex pre-filter behind
/// `PowerShellTool.isReadOnly` (`PowerShellTool.tsx:306`), the PowerShell
/// counterpart of bash's `bashCommandIsSafe_DEPRECATED` gate inside
/// `checkReadOnlyConstraints`. Returns `true` when the command should NOT be
/// treated as read-only even if its cmdlet is allowlisted.
pub fn has_sync_security_concerns(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Subexpressions: $(...) executes arbitrary code.
    if cached_regex(r"\$\(").is_match(trimmed) {
        return true;
    }
    // Splatting: `@variable` at a token start. `[^\w.]` excludes word chars and
    // `.` so `user@example.com` and `file.@{u}` are not splats.
    if cached_regex(r"(?:^|[^\w.])@\w+").is_match(trimmed) {
        return true;
    }
    // Member invocations: `.Method()` can call arbitrary .NET methods.
    if cached_regex(r"\.\w+\s*\(").is_match(trimmed) {
        return true;
    }
    // Assignments modify state.
    if cached_regex(r"\$\w+\s*[+\-*/]?=").is_match(trimmed) {
        return true;
    }
    // Stop-parsing: --% passes the rest raw to a native command.
    if trimmed.contains("--%") {
        return true;
    }
    // UNC paths: \\server\share or //server/share ⇒ network request plus an
    // NTLM/Kerberos credential leak.
    if trimmed.contains("\\\\") || has_double_slash_not_after_colon(trimmed) {
        return true;
    }
    // Static method calls: [Type]::Method().
    if trimmed.contains("::") {
        return true;
    }
    false
}

// ============================================================================
// External command validation (`:1537-1823`)
// ============================================================================

/// `DANGEROUS_GIT_GLOBAL_FLAGS` (`:1537-1553`).
const DANGEROUS_GIT_GLOBAL_FLAGS: &[&str] = &[
    "-c",
    "-C",
    "--exec-path",
    "--config-env",
    "--git-dir",
    "--work-tree",
    // `--attr-source` creates a parser differential: git treats the token after
    // the tree-ish value as a pathspec, so the NEXT token is the real
    // subcommand. Verified with GIT_TRACE. Rejected outright, not skipped.
    "--attr-source",
];

/// `GIT_GLOBAL_FLAGS_WITH_VALUES` (`:1566-1576`) — flags that consume a
/// space-separated value, so the loop must advance by two. Audited complete
/// against `man git` + GIT_TRACE for git 2.51.
const GIT_GLOBAL_FLAGS_WITH_VALUES: &[&str] = &[
    "-c",
    "-C",
    "--exec-path",
    "--config-env",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--super-prefix",
    "--shallow-file",
];

/// `DANGEROUS_GIT_SHORT_FLAGS_ATTACHED` (`:1582`) — git accepts
/// `-c<name>=<value>` and `-C<path>` with no space, so these need prefix
/// matching rather than exact.
const DANGEROUS_GIT_SHORT_FLAGS_ATTACHED: &[&str] = &["-c", "-C"];

/// The `(raw, args) -> dangerous` callbacks the shared tables carry, wired to
/// the bash port's [`DangerousCallback`] so they drop into [`CommandConfig`].
fn callback_of(key: &str) -> Option<DangerousCallback> {
    match key {
        "git reflog" => Some(super::powershell_shared_commands::git_reflog_dangerous),
        "git remote show" => Some(super::powershell_shared_commands::git_remote_show_dangerous),
        "git remote" => Some(super::powershell_shared_commands::git_remote_dangerous),
        "git tag" => Some(super::powershell_shared_commands::git_tag_dangerous),
        "git branch" => Some(super::powershell_shared_commands::git_branch_dangerous),
        _ => {
            if key.starts_with("gh ") {
                Some(super::powershell_shared_commands::gh_is_dangerous_callback)
            } else {
                None
            }
        }
    }
}

/// `isGitSafe` (`:1584-1701`).
pub fn is_git_safe(args: &[String]) -> bool {
    if args.is_empty() {
        return true;
    }
    // SECURITY: a `$` anywhere means a runtime-expanded variable the validator
    // saw as literal text: `git diff $VAR` with VAR='--output=/tmp/evil' writes
    // a file. Generalises the ls-remote guard to every subcommand.
    if args.iter().any(|a| a.contains('$')) {
        return false;
    }
    // Skip the global flags before the subcommand, rejecting dangerous ones and
    // consuming the value token of flags that take a detached one.
    let mut idx = 0usize;
    while idx < args.len() {
        let Some(arg) = args.get(idx) else { break };
        if !arg.starts_with('-') {
            break;
        }
        // Attached-form short flags. The `arg[len..] != '-'` guard applies to
        // `-c` only (git config keys never start with `-`); NOT to `-C`, since
        // a directory path can start with `-` — `git -C-trap status` must
        // reject.
        let mut reject = false;
        for short_flag in DANGEROUS_GIT_SHORT_FLAGS_ATTACHED {
            let short_len = char_len(short_flag);
            if char_len(arg) > short_len
                && arg.starts_with(short_flag)
                && (*short_flag == "-C" || !arg[short_len..].starts_with('-'))
            {
                reject = true;
            }
        }
        if reject {
            return false;
        }
        let has_inline_value = arg.contains('=');
        let flag_name = if has_inline_value {
            // `arg.split('=')[0] || ''`
            arg.split('=').next().unwrap_or_default().to_string()
        } else {
            arg.clone()
        };
        if DANGEROUS_GIT_GLOBAL_FLAGS.contains(&flag_name.as_str()) {
            return false;
        }
        if !has_inline_value && GIT_GLOBAL_FLAGS_WITH_VALUES.contains(&flag_name.as_str()) {
            idx += 2;
        } else {
            idx += 1;
        }
    }
    if idx >= args.len() {
        return true;
    }

    // Two-word subcommand first ('stash list', 'config --get', 'remote show').
    let first = args[idx].to_lowercase();
    let second = args
        .get(idx + 1)
        .map(|a| a.to_lowercase())
        .unwrap_or_default();
    let (config, subcommand_tokens) =
        match shared_command_config(&format!("git {first} {second}"), callback_of) {
            Some(config) => (config, 2usize),
            None => match shared_command_config(&format!("git {first}"), callback_of) {
                Some(config) => (config, 1usize),
                None => return false,
            },
        };

    let flag_args: Vec<String> = args.iter().skip(idx + subcommand_tokens).cloned().collect();

    // ls-remote with a URL exfiltrates data (secrets encoded in the hostname ⇒
    // DNS/HTTP). `@` covers git@host:path, `$` a variable that expands later.
    if first == "ls-remote" {
        for arg in &flag_args {
            if !arg.starts_with('-')
                && (arg.contains("://")
                    || arg.contains('@')
                    || arg.contains(':')
                    || arg.contains('$'))
            {
                return false;
            }
        }
    }

    if let Some(callback) = config.additional_command_is_dangerous_callback
        && callback("", &flag_args)
    {
        return false;
    }
    validate_flags(
        &flag_args,
        0,
        &config,
        &ValidateFlagsOptions {
            command_name: Some("git"),
            raw_command: None,
            xargs_target_commands: None,
        },
    )
}

/// `isGhSafe` (`:1703-1757`) — gh is network-dependent, so ant users only.
pub fn is_gh_safe(args: &[String], user_type_is_ant: bool) -> bool {
    if !user_type_is_ant {
        return false;
    }
    if args.is_empty() {
        return true;
    }
    let mut config: Option<CommandConfig> = None;
    let mut subcommand_tokens = 0usize;
    if args.len() >= 2
        && let Some(found) = shared_command_config(
            &format!("gh {} {}", args[0].to_lowercase(), args[1].to_lowercase()),
            callback_of,
        )
    {
        config = Some(found);
        subcommand_tokens = 2;
    }
    if config.is_none()
        && let Some(found) =
            shared_command_config(&format!("gh {}", args[0].to_lowercase()), callback_of)
    {
        config = Some(found);
        subcommand_tokens = 1;
    }
    let Some(config) = config else {
        return false;
    };
    let flag_args: Vec<String> = args.iter().skip(subcommand_tokens).cloned().collect();
    // Every gh subcommand is network-facing, so a variable arg is an exfil
    // vector: `gh search repos $env:SECRET_API_KEY`.
    if flag_args.iter().any(|a| a.contains('$')) {
        return false;
    }
    if let Some(callback) = config.additional_command_is_dangerous_callback
        && callback("", &flag_args)
    {
        return false;
    }
    validate_flags(
        &flag_args,
        0,
        &config,
        &ValidateFlagsOptions {
            command_name: None,
            raw_command: None,
            xargs_target_commands: None,
        },
    )
}

/// `isDockerSafe` (`:1759-1807`).
pub fn is_docker_safe(args: &[String]) -> bool {
    if args.is_empty() {
        return true;
    }
    // SECURITY: blanket `$` rejection over ALL args, BEFORE the fast path. Its
    // previous position (after the fast path) never fired, so
    // `docker ps --format $env:AWS_SECRET_ACCESS_KEY` auto-allowed and docker
    // echoed the secret in its error. args[0] (the subcommand slot) can be
    // `$env:X` too, hence `args` and not `flagArgs`.
    if args.iter().any(|a| a.contains('$')) {
        return false;
    }
    let one_word_key = format!("docker {}", args[0].to_lowercase());
    // `EXTERNAL_READONLY_COMMANDS` ('docker ps', 'docker images') carry no flag
    // constraints.
    if EXTERNAL_READONLY_COMMANDS.contains(&one_word_key.as_str()) {
        return true;
    }
    let Some(config) = shared_command_config(&one_word_key, callback_of) else {
        return false;
    };
    let flag_args: Vec<String> = args.iter().skip(1).cloned().collect();
    if let Some(callback) = config.additional_command_is_dangerous_callback
        && callback("", &flag_args)
    {
        return false;
    }
    validate_flags(
        &flag_args,
        0,
        &config,
        &ValidateFlagsOptions {
            command_name: None,
            raw_command: None,
            xargs_target_commands: None,
        },
    )
}

/// `isDotnetSafe` (`:1809-1823`) — dotnet has no subcommand here, only
/// top-level informational flags, and EVERY arg must be one.
pub fn is_dotnet_safe(args: &[String]) -> bool {
    !args.is_empty()
        && args
            .iter()
            .all(|a| DOTNET_READ_ONLY_FLAGS.contains(&a.to_lowercase().as_str()))
}

/// `isExternalCommandSafe` (`:1522-1535`).
pub fn is_external_command_safe(command: &str, args: &[String], user_type_is_ant: bool) -> bool {
    match command {
        "git" => is_git_safe(args),
        "gh" => is_gh_safe(args, user_type_is_ant),
        "docker" => is_docker_safe(args),
        "dotnet" => is_dotnet_safe(args),
        _ => false,
    }
}

// ============================================================================
// `isAllowlistedCommand` (`:1310-1516`)
// ============================================================================

/// One command element against the allowlist. Gate order, exactly as legacy:
/// the `nameType == 'application'` gate (with the `SAFE_EXTERNAL_EXES`
/// raw-first-token bypass) ⇒ allowlist lookup ⇒ regex ⇒ callback ⇒ the
/// argument-type whitelist ⇒ external-command dispatch ⇒ flag validation.
///
/// `platform_windows` stands in for legacy's inline `process.platform ===
/// 'win32'` reads (`:1463`, `:1484`) — the extra `/`-prefixed flag spelling
/// native executables accept on Windows.
pub fn is_allowlisted_command(
    cmd: &PsCommandElement,
    original_command: &str,
    platform_windows: bool,
    user_type_is_ant: bool,
) -> bool {
    // SECURITY: nameType is computed from the RAW (pre-stripModulePrefix) name.
    // 'application' means the name contains `.` `\` or `/` — PowerShell resolves
    // it as a file path, so the cmdlet allowlist (written for cmdlets) must not
    // vouch for it. `scripts\Get-Process` would otherwise auto-allow a local
    // .ps1. Known collateral: module-qualified names prompt too.
    if cmd.name_type == "application" {
        // Match the raw first token of cmd.text, NOT cmd.name:
        // stripModulePrefix collapses `scripts\where.exe` → `where.exe` while
        // the text keeps the raw form, so only a PATH-resolved where.exe passes.
        let raw_first_token = cmd
            .text
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_lowercase();
        if !SAFE_EXTERNAL_EXES.contains(&raw_first_token.as_str()) {
            return false;
        }
    }

    let Some(config) = lookup_allowlist(&cmd.name) else {
        return false;
    };

    // `config.regex` — no CMDLET_ALLOWLIST entry has one (see the module doc),
    // so this step is structurally absent.

    if let Some(callback) = config.callback {
        let dangerous = match callback {
            CmdletCallback::ArgLeaksValue => arg_leaks_value(Some(cmd)),
            CmdletCallback::Ipconfig => ipconfig_is_dangerous(&cmd.args),
            CmdletCallback::Hostname => hostname_is_dangerous(&cmd.args),
            CmdletCallback::Route => route_is_dangerous(Some(cmd)),
        };
        if dangerous {
            return false;
        }
    }

    // SECURITY: whitelist the argument element types. Only StringConstant and
    // Parameter are statically verifiable; everything else expands or evaluates
    // at runtime (`Get-Process $env:SECRET` errors with the secret in the
    // message, `@{k=$env:SECRET}` and `[string]$env:SECRET` likewise).
    // `hasSyncSecurityConcerns` misses a bare `$var` and
    // `deriveSecurityFlags` has no 'Variable' case, so this closes the gap for
    // the non-file cmdlets; the file cmdlets are covered by
    // SAFE_PATH_ELEMENT_TYPES in the path validator.
    //
    // Placement: BEFORE external-command dispatch, so git/gh/docker/dotnet get
    // it too (defense-in-depth over their string-based `$` checks).
    if command_args_leak(cmd) {
        return false;
    }

    let canonical = resolve_to_canonical(&cmd.name);

    if matches!(canonical.as_str(), "git" | "gh" | "docker" | "dotnet") {
        return is_external_command_safe(&canonical, &cmd.args, user_type_is_ant);
    }

    validate_cmdlet_flags(cmd, &config, &canonical, platform_windows, original_command)
}

/// The tail of `isAllowlistedCommand` (`:1444-1515`): cmdlet detection, the
/// `allowAllFlags` short-circuit, the empty-`safeFlags` reject-all-flags
/// default, then the per-flag allowlist walk.
fn validate_cmdlet_flags(
    cmd: &PsCommandElement,
    config: &CmdletConfig,
    canonical: &str,
    platform_windows: bool,
    _original_command: &str,
) -> bool {
    // Cmdlets always use `-`-prefixed parameters, so `/tmp` is a path and not a
    // flag; native exes on Windows accept `/S`. Detect cmdlets by the
    // Verb-Noun canonical shape.
    let is_cmdlet = canonical.contains('-');

    if config.allow_all_flags {
        return true;
    }
    if config.safe_flags.is_empty() {
        // Empty/missing safeFlags means "positional args only, REJECT all
        // flags" — NOT "accept everything". Commands must opt in.
        let has_flags = cmd.args.iter().enumerate().any(|(i, arg)| {
            if is_cmdlet {
                is_power_shell_parameter(arg, cmd.element_type_at(i + 1))
            } else {
                arg.starts_with('-') || (platform_windows && arg.starts_with('/'))
            }
        });
        return !has_flags;
    }

    for (i, arg) in cmd.args.iter().enumerate() {
        // elementTypes is ground truth for parameter detection: PowerShell's
        // tokenizer accepts en-dash/em-dash/horizontal-bar as a parameter
        // prefix, and a raw `startsWith('-')` check would miss `–ComputerName`.
        let is_flag = if is_cmdlet {
            is_power_shell_parameter(arg, cmd.element_type_at(i + 1))
        } else {
            arg.starts_with('-') || (platform_windows && arg.starts_with('/'))
        };
        if !is_flag {
            continue;
        }
        // Normalise a Unicode dash to ASCII for comparison (safeFlags entries
        // are always written with ASCII `-`); native entries keep `/`.
        //
        // `slice(1)` must drop one CHARACTER, not one byte. This branch is only
        // reached for args the tokenizer typed as parameters, and
        // `is_power_shell_parameter` accepts `–`/`—`/`―` (3 UTF-8 bytes each)
        // and `/` as a parameter prefix, so `–ComputerName` lands here — where
        // `&arg[1..]` panics inside the dash. Legacy does `'-' + arg.slice(1)`
        // (`readOnlyValidation.ts:1489`) and cannot throw.
        let param_name = if is_cmdlet {
            // `collect` rather than a byte slice: dropping one CHARACTER is what
            // legacy's `slice(1)` does, and `Skip<Chars>` has no `as_str()` at all
            // (`arg[1..]` would panic inside a 3-byte dash).
            format!("-{}", arg.chars().skip(1).collect::<String>())
        } else {
            arg.clone()
        };
        let param_name = match param_name.find(':') {
            // Strip a colon-bound value (`-Encoding:utf8` → `-Encoding`).
            Some(colon) if colon > 0 => param_name[..colon].to_string(),
            _ => param_name,
        };
        let param_lower = param_name.to_lowercase();
        // Common parameters (-Verbose, -ErrorAction, …) are accepted by every
        // cmdlet via [CmdletBinding()] and only route streams, so they cannot
        // make a read-only cmdlet write. Cmdlets only — native exes have no
        // common parameters.
        if is_cmdlet && is_common_parameter(&param_lower) {
            continue;
        }
        if !config
            .safe_flags
            .iter()
            .any(|flag| flag.to_lowercase() == param_lower)
        {
            return false;
        }
    }
    true
}

// ============================================================================
// `isReadOnlyCommand` (`:1168-1305`)
// ============================================================================

/// `isReadOnlyCommand(command, parsed)` — the read-only auto-allow gate.
///
/// This is the composed gate, not just the isolated legacy function: it applies
/// legacy's step-4.5 allowlist checks AND the step-5 fail-closed shape gate
/// ([`is_provably_safe_statement`], `powershellPermissions.ts:1527`, `:1593-1597`)
/// before anything can pass. See the module doc for the one synthetic shape this
/// rejects that step 4.5 alone would allow, and why that direction is
/// fail-closed rather than a widening.
///
/// `parsed: None` reproduces legacy's sync call site (`PowerShellTool.tsx:315`)
/// and its documented limitation: without the AST, statements and pipelines
/// cannot be split, so the answer is `false`.
pub fn is_read_only_command(
    command: &str,
    parsed: Option<&PsParsed>,
    platform_windows: bool,
    user_type_is_ant: bool,
) -> bool {
    if command.trim().is_empty() {
        return false;
    }
    // If no parsed AST available, conservatively return false.
    let Some(parsed) = parsed else {
        return false;
    };
    if !parsed.valid {
        return false;
    }

    let security = derive_security_flags(parsed);
    // Reject commands with script blocks — the code inside them cannot be
    // verified: `Get-Process | ForEach-Object { Remove-Item C:\foo }` looks
    // like a safe pipeline.
    if security.has_script_blocks
        || security.has_sub_expressions
        || security.has_expandable_strings
        || security.has_splatting
        || security.has_member_invocations
        || security.has_assignments
        || security.has_stop_parsing
    {
        return false;
    }

    let segments = get_pipeline_segments(parsed);
    if segments.is_empty() {
        return false;
    }

    // SECURITY: a compound that changes the cwd cannot be auto-classified,
    // because later statements' relative paths resolve at runtime against a
    // directory the validator never saw (finding #27:
    // `Set-Location ~; Get-Content ./.ssh/id_rsa` — both cmdlets are
    // allowlisted, so without this guard the compound auto-allows and the Read
    // deny rule is missed). Broader than bash's cd+git scoping.
    let total_commands: usize = segments.iter().map(|seg| seg.commands.len()).sum();
    if total_commands > 1 {
        let has_cd = segments.iter().any(|seg| {
            seg.commands
                .iter()
                .any(|cmd| is_cwd_changing_cmdlet(&cmd.name, platform_windows))
        });
        if has_cd {
            return false;
        }
    }

    for pipeline in segments {
        // Legacy's step-5 fail-closed shape gate (`powershellPermissions.ts:1527`,
        // `:1593-1597`): only a PipelineAst whose every element is a CommandAst
        // is a statement the allowlist can vouch for. Assignments, control flow,
        // chain operators and expression sources fall through by construction, so
        // no future AST type can auto-allow by accident. See the module doc for
        // the one synthetic shape this rejects beyond step 4.5.
        if !is_provably_safe_statement(pipeline) {
            return false;
        }
        if pipeline.commands.is_empty() {
            return false;
        }
        // Reject file redirections. `> $null` discards output, and a merging
        // `2>&1` writes nothing, so neither disqualifies read-only status.
        if !pipeline.redirections.is_empty() {
            let has_file = pipeline
                .redirections
                .iter()
                .any(|r| !r.is_merging && !is_null_redirection_target(&r.target));
            if has_file {
                return false;
            }
        }
        let Some(first_cmd) = pipeline.commands.first() else {
            return false;
        };
        if !is_allowlisted_command(first_cmd, command, platform_windows, user_type_is_ant) {
            return false;
        }
        for cmd in pipeline.commands.iter().skip(1) {
            // nameType gate: `scripts\Out-Null` is stripped to `Out-Null` and
            // would match SAFE_OUTPUT_CMDLETS by name, but PowerShell runs a
            // local script.
            if cmd.name_type == "application" {
                return false;
            }
            // `isSafeOutputCommand` is name-only, so short-circuit ONLY a
            // zero-arg invocation. With args,
            // `Get-Process | Out-String -InputObject:(Remove-Item /tmp/x)`
            // would auto-allow and the paren would run.
            if is_safe_output_command(&cmd.name) && cmd.args.is_empty() {
                continue;
            }
            // The migrated pipeline-tail transformers (`PIPELINE_TAIL_CMDLETS`,
            // `readOnlyValidation.ts:931-943`) are the narrow fallback that
            // `isAllowlistedPipelineTail` exists for (`:1052-1061`). They are a
            // strict subset of the full allowlist arm below — same names, same
            // `argLeaksValue`/flag validation — so this arm can only preserve a
            // decision, never widen one.
            if is_allowlisted_pipeline_tail(cmd, command, platform_windows, user_type_is_ant) {
                continue;
            }
            if !is_allowlisted_command(cmd, command, platform_windows, user_type_is_ant) {
                return false;
            }
        }
        // SECURITY: reject statements with nested commands — CommandAsts inside
        // script-block arguments, colon-bound ParenExpressionAsts or other
        // non-top-level positions. Such a statement is by definition not a
        // simple read-only invocation: the sub-pipelines bypass the checks above.
        if pipeline
            .nested_commands
            .as_ref()
            .is_some_and(|nested| !nested.is_empty())
        {
            return false;
        }
    }

    true
}

/// Conservative production fallback used when the host cannot provide the
/// PowerShell parser JSON.  The full AST validator above remains the oracle
/// path; this accepts only one simple, argument-free read cmdlet and rejects
/// every operator, variable, script block, redirection, pipeline and flag that
/// could alter execution.  That gives ordinary `Get-Location`/`Get-Date`
/// calls the legacy read-only fast path without pretending a raw command is an
/// AST.
pub fn is_simple_read_only_command(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|ch| {
            matches!(
                ch,
                ';' | '|' | '&' | '>' | '<' | '{' | '}' | '$' | '(' | ')' | '`'
            )
        })
    {
        return false;
    }
    let mut words = trimmed.split_whitespace();
    let Some(name) = words.next() else {
        return false;
    };
    if words.next().is_some() {
        return false;
    }
    matches!(
        name.to_ascii_lowercase().as_str(),
        "get-childitem"
            | "gci"
            | "dir"
            | "get-content"
            | "gc"
            | "type"
            | "get-location"
            | "pwd"
            | "get-date"
            | "get-process"
            | "gps"
            | "get-service"
            | "measure-object"
    )
}

#[cfg(test)]
mod simple_read_only_tests {
    use super::is_simple_read_only_command;

    #[test]
    fn accepts_safe_single_read_cmdlets_only() {
        for command in ["Get-Location", "pwd", "Get-Date", "gci"] {
            assert!(is_simple_read_only_command(command), "{command}");
        }
        for command in [
            "Get-Location; Remove-Item x",
            "Get-Process | Out-String",
            "Get-Content $env:SECRET",
            "Get-Location -Verbose",
            "Set-Location x",
            "Get-Command",
            "Get-Help",
        ] {
            assert!(!is_simple_read_only_command(command), "{command}");
        }
    }
}

// ============================================================================
// The three inline CMDLET_ALLOWLIST callbacks (`:705`, `:749`, `:777`)
// ============================================================================

/// `ipconfig`'s callback (`:705-712`): reject any positional. macOS
/// `ipconfig set <iface> <mode>` writes system config and safeFlags only
/// validates explicit flags.
pub fn ipconfig_is_dangerous(args: &[String]) -> bool {
    args.iter()
        .any(|a| !a.starts_with('/') && !a.starts_with('-'))
}

/// `hostname`'s callback (`:749-755`): reject any positional — `hostname NAME`
/// sets the hostname on Linux/macOS, and `-F FILE`/`--file=FILE` set it from a
/// file (absent from safeFlags for that reason).
pub fn hostname_is_dangerous(args: &[String]) -> bool {
    args.iter().any(|a| !a.starts_with('-'))
}

/// `route`'s callback (`:777-791`): `route [-f] [-p] [-4|-6] VERB [args…]`, so
/// the FIRST non-flag positional is the verb and only `print` is read-only.
/// Position-insensitive matching (the old `args.some(a => a === 'print')`) let
/// `route add … print` through, since `print` there is a trailing display
/// modifier.
pub fn route_is_dangerous(element: Option<&PsCommandElement>) -> bool {
    let Some(element) = element else {
        return true;
    };
    match element.args.iter().find(|a| !a.starts_with('-')) {
        Some(verb) => verb.to_lowercase() != "print",
        // `verb?.toLowerCase() !== 'print'` with verb undefined ⇒ dangerous.
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_size_matches_the_live_legacy_object() {
        // Captured: `.tmp-ps-val-probe/tables.json` → allowlistKeys.length.
        assert_eq!(cmdlet_allowlist().len(), 85);
    }

    #[test]
    fn resolve_to_canonical_strips_pathext_only_for_bare_names() {
        for (name, expected) in [
            ("git.exe", "git"),
            ("GIT.CMD", "git"),
            ("git.bat", "git"),
            ("git.com", "git"),
            ("git.ps1", "git.ps1"),
            ("scripts\\git.exe", "scripts\\git.exe"),
            ("./git", "./git"),
            ("ls", "get-childitem"),
            ("md", "new-item"),
            ("mkdir", "new-item"),
            ("Get-Content", "get-content"),
            ("rm", "remove-item"),
            ("", ""),
        ] {
            assert_eq!(resolve_to_canonical(name), expected, "{name}");
        }
        // Prototype-pollution names must not resolve to anything inherited.
        assert_eq!(resolve_to_canonical("constructor"), "constructor");
        assert_eq!(resolve_to_canonical("__proto__"), "__proto__");
        assert_eq!(resolve_to_canonical("toString"), "tostring");
    }

    #[test]
    fn lookup_falls_back_to_the_canonical_name() {
        assert!(lookup_allowlist("Get-ChildItem").is_some());
        assert!(lookup_allowlist("ls").is_some(), "alias → get-childitem");
        assert!(lookup_allowlist("GCI").is_some());
        assert!(lookup_allowlist("Invoke-Expression").is_none());
        assert!(lookup_allowlist("Select-Xml").is_none(), "XXE removal");
        assert!(
            lookup_allowlist("Get-Command").is_none(),
            "autoload removal"
        );
        assert!(lookup_allowlist("Get-Help").is_none(), "autoload removal");
        assert!(
            lookup_allowlist("Test-Json").is_none(),
            "$ref fetch removal"
        );
        assert!(
            lookup_allowlist("Get-Clipboard").is_none(),
            "secret exposure"
        );
        assert!(lookup_allowlist("Get-WmiObject").is_none(), "ICMP/network");
        assert!(lookup_allowlist("netsh").is_none(), "grammar too complex");
        assert!(lookup_allowlist("man").is_none(), "aliases get-help");
    }

    #[test]
    fn cwd_changing_names_are_windows_aware() {
        for name in [
            "Set-Location",
            "cd",
            "sl",
            "chdir",
            "Push-Location",
            "pushd",
            "Pop-Location",
            "popd",
            "New-PSDrive",
        ] {
            assert!(is_cwd_changing_cmdlet(name, true), "{name} windows");
            assert!(is_cwd_changing_cmdlet(name, false), "{name} posix");
        }
        // ndr/mount are New-PSDrive aliases on Windows only.
        assert!(is_cwd_changing_cmdlet("ndr", true));
        assert!(is_cwd_changing_cmdlet("mount", true));
        assert!(!is_cwd_changing_cmdlet("ndr", false));
        assert!(
            !is_cwd_changing_cmdlet("mount", false),
            "on POSIX mount is mount(8)"
        );
        assert!(!is_cwd_changing_cmdlet("Get-Location", true));
    }

    #[test]
    fn safe_output_set_is_only_out_null() {
        assert!(is_safe_output_command("Out-Null"));
        assert!(!is_safe_output_command("out-string"), "moved to allowlist");
        assert!(
            !is_safe_output_command("Format-Table"),
            "moved to allowlist"
        );
        assert!(
            !is_safe_output_command("Write-Output"),
            "moved to allowlist"
        );
        assert_eq!(SAFE_OUTPUT_CMDLETS, &["out-null"]);
    }

    /// `isAllowlistedPipelineTail` (`readOnlyValidation.ts:1052-1061`) — the
    /// 11 migrated transformers, each still gated by `isAllowlistedCommand`'s
    /// own `argLeaksValue`/flag validation. Pins the two boundaries the wiring
    /// depends on: the helper accepts nothing outside `PIPELINE_TAIL_CMDLETS`
    /// (so it cannot replace the full allowlist arm — `Get-Date`,
    /// `Write-Output` and `Out-Null` are allowlisted/safe-output but not tails)
    /// and it accepts nothing the full allowlist rejects (so adding the arm to
    /// the read-only tail loop is decision-preserving).
    #[test]
    fn allowlisted_pipeline_tail_is_a_strict_subset_of_the_allowlist() {
        let element =
            |name: &str, args: &[&str], element_types: Vec<CommandElementType>| PsCommandElement {
                name: name.to_owned(),
                name_type: "cmdlet".to_owned(),
                element_type: PipelineElementType::CommandAst,
                args: args.iter().map(|arg| (*arg).to_owned()).collect(),
                text: if args.is_empty() {
                    name.to_owned()
                } else {
                    format!("{name} {}", args.join(" "))
                },
                element_types: Some(element_types),
                children: None,
                redirections: None,
            };
        let plain = |name: &str| element(name, &[], vec![CommandElementType::StringConstant]);

        for name in [
            "Format-Table",
            "format-list",
            "Format-Wide",
            "Format-Custom",
            "Measure-Object",
            "Select-Object",
            "Sort-Object",
            "Group-Object",
            "Where-Object",
            "Out-String",
            "Out-Host",
            "ft",
        ] {
            let cmd = plain(name);
            assert!(
                is_allowlisted_pipeline_tail(&cmd, name, true, false),
                "{name} must be a pipeline tail"
            );
            assert!(
                is_allowlisted_command(&cmd, name, true, false),
                "{name} is a subset member, so the full allowlist must accept it too"
            );
        }

        // Allowlisted/safe-output names that are deliberately NOT tails.
        for name in ["Get-Date", "Write-Output", "Out-Null"] {
            assert!(
                !is_allowlisted_pipeline_tail(&plain(name), name, true, false),
                "{name} is not in PIPELINE_TAIL_CMDLETS"
            );
        }

        // Arg validation still applies: a variable arg leaks through the tail.
        let leaky = element(
            "Format-Table",
            &["$env:SECRET"],
            vec![
                CommandElementType::StringConstant,
                CommandElementType::Variable,
            ],
        );
        assert!(
            !is_allowlisted_pipeline_tail(&leaky, "Format-Table $env:SECRET", true, false),
            "argLeaksValue must reject a variable argument on the tail"
        );
        // A script block is `Other`, also rejected.
        let block = element(
            "Where-Object",
            &["{ $_.Name }"],
            vec![
                CommandElementType::StringConstant,
                CommandElementType::ScriptBlock,
            ],
        );
        assert!(!is_allowlisted_pipeline_tail(
            &block,
            "Where-Object { $_.Name }",
            true,
            false
        ));
        // A path-like raw name fails the nameType gate even though the stripped
        // name is a tail cmdlet.
        let mut spoofed = plain("Format-Table");
        spoofed.name_type = "application".to_owned();
        spoofed.text = "scripts\\Format-Table".to_owned();
        assert!(
            !is_allowlisted_pipeline_tail(&spoofed, "scripts\\Format-Table", true, false),
            "scripts\\Format-Table must not pass the nameType gate"
        );
    }

    /// Legacy's pattern is `/(?<!:)\/\//` —
    /// `src/tools/PowerShellTool/readOnlyValidation.ts:1149`:
    /// `if (/\\\\/.test(trimmed) || /(?<!:)\/\//.test(trimmed))`.
    /// A `(?<!:)` lookbehind is ONE character wide, so the exemption applies
    /// only to a `//` whose IMMEDIATELY preceding character is `:`. Probed
    /// against the live legacy function (`.tmp-validator-probe/probe.ts`),
    /// and mirrored by the captured table row `("a:b//c", true)` in
    /// [`crate::tools::powershell_readonly_corpus::SYNC_CONCERNS_CASES`].
    #[test]
    fn double_slash_lookbehind_is_one_character_wide() {
        // The exemption itself: `:` directly before `//`.
        assert!(!has_double_slash_not_after_colon("http://x"));
        assert!(!has_double_slash_not_after_colon("x://"));
        assert!(!has_double_slash_not_after_colon("://x"));
        assert!(!has_double_slash_not_after_colon("C://Users"));
        // Violations: nothing, or a non-`:`, directly before `//`.
        assert!(has_double_slash_not_after_colon("//server/share"));
        assert!(has_double_slash_not_after_colon("a//b"));
        assert!(has_double_slash_not_after_colon("ab//c"));
        // The one-char width, pinned three ways. A "there is no colon ANYWHERE
        // before this" rule would exempt all four of these; legacy does not —
        // every one is `true` from the live `hasSyncSecurityConcerns`.
        assert!(
            has_double_slash_not_after_colon("a:b//c"),
            "the character before `//` is `b`, not `:`, so the lookbehind holds"
        );
        assert!(
            has_double_slash_not_after_colon(":a//b"),
            "colon at index 0 is two back"
        );
        assert!(
            has_double_slash_not_after_colon("x:y:z//w"),
            "any number of earlier colons"
        );
        // A URL's first `//` is exempt; a SECOND `//` further along is not, so
        // the rule is per-occurrence and one character wide, not per-string.
        assert!(
            has_double_slash_not_after_colon("http://a//b"),
            "exemption does not extend to a later `//` in the same string"
        );
        // Singles and empty never match.
        assert!(!has_double_slash_not_after_colon("/"));
        assert!(!has_double_slash_not_after_colon(""));
    }

    // ======================================================================
    // Differential replay — `.tmp-ps-corpus-probe/` under bun. Every expected
    // value below is the legacy function's own output, not a reading of the
    // TypeScript. See `super::powershell_readonly_corpus` for the capture.
    // ======================================================================

    use crate::tools::powershell_ast::powershell_readonly_corpus as corpus;

    /// The corpus invariant the wired shape gate rests on:
    /// `is_read_only_command` never returns `true` for a command with a
    /// statement [`is_provably_safe_statement`] rejects.
    ///
    /// With the gate wired as the first per-statement check (see the module
    /// doc), the implication is structural. It still guards the one place the
    /// two can drift: the allowlist / pipeline-tail / redirection checks could
    /// be loosened (the three-dead-copies failure mode of commit `3482aa4`)
    /// without anyone re-checking statement shape.
    ///
    /// Measured on the real host AST: over all 145 captured commands plus 30
    /// adversarial non-pipeline / expression-source shapes, `isReadOnlyCommand`
    /// never returned `true` for a gate-rejecting statement. The one synthetic
    /// shape where the isolated legacy function does is unreachable from a
    /// faithful parse and is pinned by
    /// `synthetic_shape_c_is_rejected_by_the_wired_shape_gate`.
    #[test]
    fn read_only_implies_provably_safe_on_every_captured_case() {
        use crate::tools::powershell_ast::powershell_readonly_corpus as corpus;
        let mut read_only_rows = 0usize;
        let mut gate_true = 0usize;
        for case in corpus::PS_CASES {
            let parsed = corpus::parsed_of(case.parsed_json);
            let ro = is_read_only_command(
                case.command,
                Some(&parsed),
                corpus::PLATFORM_WINDOWS,
                corpus::USER_TYPE_IS_ANT,
            );
            // `&&`-fold over statements; empty statement list is itself the
            // gate-rejecting shape `is_read_only_command` also rejects.
            let all_safe = parsed
                .statements
                .iter()
                .all(|stmt| is_provably_safe_statement(stmt));
            if ro {
                read_only_rows += 1;
            }
            // A row with no statement has nothing provably safe about it, so
            // `is_some_and` (not `expect`) — blank corpus rows parse to an empty
            // statement list.
            if parsed
                .statements
                .first()
                .is_some_and(|stmt| is_provably_safe_statement(stmt))
            {
                gate_true += 1;
            }
            assert!(
                !ro || all_safe,
                "read_only auto-allow without provable safety: {:?} (statements: {:?})",
                case.command,
                parsed
                    .statements
                    .iter()
                    .map(|s| (s.statement_type, s.commands.len()))
                    .collect::<Vec<_>>()
            );
        }
        // Non-vacuity: both arms exercised. 53 read-only rows (pinned by the
        // sibling replay test) and a gate that is neither always-true nor
        // always-false across the corpus.
        assert_eq!(read_only_rows, 53, "corpus lost its read-only rows");
        assert!(
            gate_true > 0 && gate_true < corpus::PS_CASES.len(),
            "the gate must discriminate on the corpus, got {gate_true}/{}",
            corpus::PS_CASES.len()
        );
    }

    /// The gate's own truth table on hand-built statements, pinning the
    /// fail-closed-by-construction property so it cannot be loosened silently.
    #[test]
    fn provably_safe_gate_is_fail_closed_by_shape() {
        let cmd = |name: &str, et: PipelineElementType| PsCommandElement {
            name: name.to_owned(),
            name_type: "cmdlet".to_owned(),
            element_type: et,
            args: vec![],
            text: name.to_owned(),
            element_types: Some(vec![CommandElementType::StringConstant]),
            children: None,
            redirections: None,
        };
        let stmt = |ty: StatementType, cmds: Vec<PsCommandElement>| PsStatement {
            statement_type: ty,
            commands: cmds,
            redirections: vec![],
            text: String::new(),
            nested_commands: None,
            security_patterns: None,
        };
        // A PipelineAst of only CommandAst elements is the single shape allowed.
        assert!(is_provably_safe_statement(&stmt(
            StatementType::PipelineAst,
            vec![cmd("Get-Process", PipelineElementType::CommandAst)],
        )));
        // Empty command list would vacuously pass a naive `.all()` — rejected.
        assert!(!is_provably_safe_statement(&stmt(
            StatementType::PipelineAst,
            vec![],
        )));
        // Any non-pipeline statement is rejected, however safe its cmdlet.
        for ty in [
            StatementType::AssignmentStatementAst,
            StatementType::IfStatementAst,
            StatementType::PipelineChainAst,
            StatementType::ForEachStatementAst,
            StatementType::UnknownStatementAst,
        ] {
            assert!(
                !is_provably_safe_statement(&stmt(
                    ty,
                    vec![cmd("Get-Process", PipelineElementType::CommandAst)],
                )),
                "non-pipeline statement {ty:?} must fail the gate"
            );
        }
        // A PipelineAst with even one expression element is rejected.
        assert!(!is_provably_safe_statement(&stmt(
            StatementType::PipelineAst,
            vec![
                cmd("$secret", PipelineElementType::CommandExpressionAst),
                cmd("Get-Content", PipelineElementType::CommandAst),
            ],
        )));
    }

    /// The one shape where the isolated legacy `isReadOnlyCommand` and the wired
    /// shape gate disagree — and why wiring it still cannot widen auto-allow.
    ///
    /// Measured with the real legacy functions (bun probe): a `PipelineAst`
    /// whose element is a `CommandExpressionAst` but whose `.name` is a bare
    /// allowlist cmdlet ("shape C") is auto-allowed by `isReadOnlyCommand` — it
    /// is neither an assignment nor a script block, so no security flag fires,
    /// and the allowlist lookup keys off `.name` — while
    /// `isProvablySafeStatement` rejects it.
    ///
    /// Legacy's production flow reaches that statement differently: the
    /// step-4.5 allow is returned by the reduce
    /// (`powershellPermissions.ts:1369-1373`) *before* the step-5 loop, so the
    /// gate never runs for it. Rust's composed predicate applies the step-5
    /// fail-closed shape gate first, so shape C is rejected — one notch
    /// STRICTER than the TypeScript on this shape, never wider, which is the
    /// direction this lane requires.
    ///
    /// Shape C is unreachable from a faithful host parse:
    /// `transformExpressionElement` sets `name = raw.text` = the element's
    /// `Extent.Text`, which for a non-`CommandAst` pipeline element always
    /// carries its expression syntax (`(Get-Process)`, `$x`, `@(…)`, `{…}`). A
    /// probe of 1,720 whitespace-free expression spellings of all 86
    /// allowlist/safe-output names through the real PowerShell parser found no
    /// spelling that yielded a non-`CommandAst` element whose text equals a key.
    /// Both halves are pinned here: the gate rejects the statement and the
    /// composed predicate rejects the command.
    #[test]
    fn synthetic_shape_c_is_rejected_by_the_wired_shape_gate() {
        let parsed: PsParsed = serde_json::from_str(
            r#"{"valid":true,"errors":[],"statements":[{"statementType":"PipelineAst","commands":[{"name":"Get-Process","nameType":"cmdlet","elementType":"CommandExpressionAst","args":[],"text":"(Get-Process)","elementTypes":["StringConstant"]}],"redirections":[],"text":"(Get-Process)"}],"variables":[],"hasStopParsing":false,"originalCommand":"Get-Process"}"#,
        )
        .expect("shape-C AST must deserialize");
        let stmt = parsed.statements.first().unwrap();
        assert!(
            !is_provably_safe_statement(stmt),
            "shape C is precisely the statement the gate must reject"
        );
        // The gate is wired into the composed predicate, so the isolated step-4.5
        // answer (`true`) must no longer surface. If this assert ever fails, the
        // gate was dropped from `is_read_only_command`.
        assert!(
            !is_read_only_command("Get-Process", Some(&parsed), true, false),
            "shape C must be rejected by the wired step-5 shape gate"
        );
    }

    /// `isReadOnlyCommand(command, parsed)` over every captured command — the
    /// whole allowlist gate, pipeline splitting, cwd-compound guard and all.
    /// Captured against the real host AST.
    #[test]
    fn is_read_only_command_replays_every_captured_case() {
        let mut allowed = 0usize;
        for case in corpus::PS_CASES {
            let parsed = corpus::parsed_of(case.parsed_json);
            let got = is_read_only_command(
                case.command,
                Some(&parsed),
                corpus::PLATFORM_WINDOWS,
                corpus::USER_TYPE_IS_ANT,
            );
            assert_eq!(
                got, case.read_only,
                "isReadOnlyCommand({:?}) — Rust {got} vs legacy {}",
                case.command, case.read_only,
            );
            if got {
                allowed += 1;
            }
        }
        assert_eq!(
            allowed, 53,
            "legacy allowed 53 of the 145 captured commands"
        );
        assert_eq!(corpus::PS_CASES.len(), 145);
    }

    /// The step-5 seam replayed against the real host parser. Every expected
    /// value below is the legacy function's own output, captured with bun 1.4.0
    /// on this host's Windows PowerShell 5.1 parser by running
    /// `parsePowerShellCommand`/`transformRawOutput` and then calling
    /// `isReadOnlyCommand`, `isProvablySafeStatement`, `isAllowlistedPipelineTail`,
    /// `hasSyncSecurityConcerns` and `powershellCommandIsSafe` directly.
    ///
    /// `auto` is legacy's production built-in read-only auto-allow, composed the
    /// way the reduce does it: `!hasSyncSecurityConcerns && isReadOnlyCommand &&
    /// battery == passthrough` (`powershellPermissions.ts:1322`, `:1354-1368`,
    /// `:909-930`). The step-5 shape gate cannot change that column because the
    /// reduce returns the step-4.5 allow *before* the step-5 loop
    /// (`:1365-1368`); the gate's only reachable effect is the synthetic shape-C
    /// rejection pinned separately. The table still exercises the gate on every
    /// row (`gate`) and the pipeline-tail helper on every command (`tail`), so
    /// the wiring's inputs and outputs are both replayed.
    ///
    /// Rows are grouped: allowlisted pipeline tails, compound statements, file
    /// and null redirections, nested commands / expression sources.
    #[test]
    fn step_five_seam_replays_the_captured_legacy_table() {
        use crate::tools::powershell_ast::parse_power_shell_command;
        use crate::tools::powershell_security::{PsSecurityBehavior, powershell_command_is_safe};

        struct Row {
            command: &'static str,
            read_only: bool,
            /// `isProvablySafeStatement(stmt)` for each statement, in order.
            gate: &'static [bool],
            /// `isAllowlistedPipelineTail(cmd, command)` for every command of
            /// every statement, flattened in statement/element order.
            tail: &'static [bool],
            sync: bool,
            security: PsSecurityBehavior,
        }

        const ROWS: &[Row] = &[
            // --- allowlisted pipeline tails ---
            Row {
                command: "Get-Process | Get-Date",
                read_only: true,
                gate: &[true],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-Process | Format-Table",
                read_only: true,
                gate: &[true],
                tail: &[false, true],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-Process | format-list",
                read_only: true,
                gate: &[true],
                tail: &[false, true],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-Process | Sort-Object -Property Name",
                read_only: true,
                gate: &[true],
                tail: &[false, true],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-Process | Measure-Object",
                read_only: true,
                gate: &[true],
                tail: &[false, true],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-Process | Select-Object Name",
                read_only: true,
                gate: &[true],
                tail: &[false, true],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-Process | Out-String",
                read_only: true,
                gate: &[true],
                tail: &[false, true],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-Process | Out-Null",
                read_only: true,
                gate: &[true],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-Process | ft",
                read_only: true,
                gate: &[true],
                tail: &[false, true],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-Process | Format-Table $env:SECRET",
                read_only: false,
                gate: &[true],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-Process | Where-Object { $_.Name }",
                read_only: false,
                gate: &[true],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Ask,
            },
            Row {
                command: "Get-Process | Write-Output",
                read_only: true,
                gate: &[true],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            // --- compound statements ---
            Row {
                command: "Get-Date; Get-Process",
                read_only: true,
                gate: &[true, true],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-Date; Remove-Item x",
                read_only: false,
                gate: &[true, true],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Set-Location ~; Get-Content ./.ssh/id_rsa",
                read_only: false,
                gate: &[true, true],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-Date; $x = 1",
                read_only: false,
                gate: &[true, false],
                tail: &[false, false],
                sync: true,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-Date; Write-Host hi",
                read_only: true,
                gate: &[true, true],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-Date; return",
                read_only: false,
                gate: &[true, false],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            // --- redirections ---
            Row {
                command: "Get-ChildItem 2>$null",
                read_only: true,
                gate: &[true],
                tail: &[false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-ChildItem 2>&1",
                read_only: true,
                gate: &[true],
                tail: &[false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-ChildItem 1>$null",
                read_only: true,
                gate: &[true],
                tail: &[false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-ChildItem > out.txt",
                read_only: false,
                gate: &[true],
                tail: &[false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "Get-ChildItem *> out.txt",
                read_only: false,
                gate: &[true],
                tail: &[false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            // --- nested commands / expression sources ---
            Row {
                command: "Get-Process | Out-String -InputObject:(Remove-Item x)",
                read_only: false,
                gate: &[true],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Ask,
            },
            Row {
                command: "Get-ChildItem $(Get-Date)",
                read_only: false,
                gate: &[true],
                tail: &[false],
                sync: true,
                security: PsSecurityBehavior::Ask,
            },
            Row {
                command: "Get-Process | ForEach-Object { Get-Date }",
                read_only: false,
                gate: &[true],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Ask,
            },
            Row {
                command: "param($x = (Remove-Item x)); Get-Process",
                read_only: false,
                gate: &[true, false],
                tail: &[false, false],
                sync: true,
                security: PsSecurityBehavior::Ask,
            },
            Row {
                command: "trap { Remove-Item x } Get-Process",
                read_only: false,
                gate: &[true, false],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "$x | Get-Process",
                read_only: false,
                gate: &[false],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
            Row {
                command: "'literal' | Get-Process",
                read_only: false,
                gate: &[false],
                tail: &[false, false],
                sync: false,
                security: PsSecurityBehavior::Passthrough,
            },
        ];

        let mut skipped = 0usize;
        let mut auto_allowed = 0usize;
        for row in ROWS {
            let parsed = match parse_power_shell_command(row.command) {
                Some(parsed) => parsed,
                None => {
                    if cfg!(windows) {
                        panic!(
                            "live parser returned None for {:?} on Windows — the step-5 seam \
                             replay cannot be vacuous here",
                            row.command
                        );
                    }
                    eprintln!(
                        "[SKIP] no PowerShell parser on this host: {:?}",
                        row.command
                    );
                    skipped += 1;
                    continue;
                }
            };
            assert!(
                parsed.valid,
                "{:?} must parse: {:?}",
                row.command, parsed.errors
            );
            let gate: Vec<bool> = parsed
                .statements
                .iter()
                .map(is_provably_safe_statement)
                .collect();
            assert_eq!(
                gate, row.gate,
                "isProvablySafeStatement per statement for {:?}",
                row.command
            );
            let tail: Vec<bool> = parsed
                .statements
                .iter()
                .flat_map(|stmt| stmt.commands.iter())
                .map(|cmd| is_allowlisted_pipeline_tail(cmd, row.command, true, false))
                .collect();
            assert_eq!(
                tail, row.tail,
                "isAllowlistedPipelineTail per command for {:?}",
                row.command
            );
            assert_eq!(
                has_sync_security_concerns(row.command),
                row.sync,
                "hasSyncSecurityConcerns for {:?}",
                row.command
            );
            let security = powershell_command_is_safe(row.command, &parsed);
            assert_eq!(
                security.behavior, row.security,
                "powershellCommandIsSafe for {:?}",
                row.command
            );
            let read_only = is_read_only_command(row.command, Some(&parsed), true, false);
            assert_eq!(
                read_only, row.read_only,
                "isReadOnlyCommand({:?}) — Rust {read_only} vs legacy {}",
                row.command, row.read_only
            );
            let expected_auto =
                row.read_only && !row.sync && row.security == PsSecurityBehavior::Passthrough;
            let rust_auto = read_only
                && !has_sync_security_concerns(row.command)
                && security.behavior == PsSecurityBehavior::Passthrough;
            assert_eq!(
                rust_auto, expected_auto,
                "composed auto-allow for {:?} — Rust {rust_auto} vs legacy {expected_auto}",
                row.command
            );
            if expected_auto {
                auto_allowed += 1;
            }
        }
        assert_eq!(
            skipped, 0,
            "every row needs a host parser on this Windows-only port"
        );
        assert_eq!(auto_allowed, 15, "legacy auto-allowed 15 of the 30 rows");
        assert!(
            ROWS.iter().any(|row| !row.read_only),
            "the table must keep denied rows alongside allowed ones"
        );
    }

    /// The wiring invariant for the pipeline-tail arm: over the whole captured
    /// corpus, `is_allowlisted_pipeline_tail` never accepts a command that
    /// `is_allowlisted_command` rejects. The converse is false by design
    /// (`Get-Date`, `Write-Output`, `Out-Null` are allowlisted tails but not
    /// `PIPELINE_TAIL_CMDLETS` members), which is why the read-only loop keeps
    /// the full allowlist arm after this one instead of replacing it.
    #[test]
    fn pipeline_tail_arm_never_accepts_what_the_allowlist_rejects() {
        let mut tail_true = 0usize;
        for case in corpus::PS_CASES {
            let parsed = corpus::parsed_of(case.parsed_json);
            for stmt in &parsed.statements {
                for cmd in &stmt.commands {
                    let tail = is_allowlisted_pipeline_tail(
                        cmd,
                        case.command,
                        corpus::PLATFORM_WINDOWS,
                        corpus::USER_TYPE_IS_ANT,
                    );
                    let allowed = is_allowlisted_command(
                        cmd,
                        case.command,
                        corpus::PLATFORM_WINDOWS,
                        corpus::USER_TYPE_IS_ANT,
                    );
                    assert!(
                        !tail || allowed,
                        "tail arm accepted {:?} for {:?} but the allowlist did not",
                        cmd.name,
                        case.command
                    );
                    if tail {
                        tail_true += 1;
                    }
                }
            }
        }
        assert!(
            tail_true > 0,
            "the corpus must exercise the pipeline-tail arm at least once"
        );
    }

    /// With no AST the answer is `false` for every captured command, including
    /// the ones the AST lets through — the sync-call-site limitation at
    /// `PowerShellTool.tsx:300-315` that the module doc calls out.
    #[test]
    fn no_ast_always_denies_even_for_allowlisted_commands() {
        let mut would_allow = 0usize;
        for case in corpus::PS_CASES {
            let got = is_read_only_command(
                case.command,
                None,
                corpus::PLATFORM_WINDOWS,
                corpus::USER_TYPE_IS_ANT,
            );
            assert!(!got, "no-AST must deny {:?}", case.command);
            if case.read_only {
                would_allow += 1;
            }
        }
        // The test is only meaningful if the corpus contains commands that DO
        // pass with an AST — otherwise it would prove nothing about the guard.
        assert_eq!(would_allow, 53, "corpus lost its read-only rows");
    }

    /// The empty/whitespace short-circuit, pinned from the capture.
    #[test]
    fn blank_commands_denied_with_and_without_ast() {
        for case in corpus::PS_CASES {
            if case.command.trim().is_empty() {
                let parsed = corpus::parsed_of(case.parsed_json);
                assert!(
                    !is_read_only_command(
                        case.command,
                        Some(&parsed),
                        corpus::PLATFORM_WINDOWS,
                        corpus::USER_TYPE_IS_ANT
                    ),
                    "blank input must deny: {:?}",
                    case.command
                );
            }
        }
    }

    /// `resolveToCanonical` — Windows PATHEXT stripping plus the alias hop,
    /// including the names the `Object.create(null)` defence covers.
    #[test]
    fn resolve_to_canonical_replays_the_captured_table() {
        for (name, expected) in corpus::CANONICAL_NAME_CASES {
            assert_eq!(resolve_to_canonical(name), *expected, "{name:?}");
        }
        assert_eq!(corpus::CANONICAL_NAME_CASES.len(), 37);
    }

    /// `isCwdChangingCmdlet` on the captured platform. The `ndr`/`mount`
    /// split is Windows-only and this is the table that pins it.
    #[test]
    fn cwd_changing_replays_on_the_captured_platform() {
        for (name, expected) in corpus::CWD_CHANGING_CASES {
            assert_eq!(
                is_cwd_changing_cmdlet(name, corpus::PLATFORM_WINDOWS),
                *expected,
                "{name:?} windows={}",
                corpus::PLATFORM_WINDOWS,
            );
        }
    }

    #[test]
    fn safe_output_command_replays_the_captured_table() {
        for (name, expected) in corpus::SAFE_OUTPUT_CASES {
            assert_eq!(is_safe_output_command(name), *expected, "{name:?}");
        }
    }

    /// `hasSyncSecurityConcerns` and its `(?<!:)\/\/` lookbehind — the piece
    /// the `regex` crate cannot express and [`has_double_slash_not_after_colon`]
    /// hand-rolls. Legacy output over 23 shapes, including `C://Users` and
    /// `file://x`.
    #[test]
    fn has_sync_security_concerns_replays_the_captured_table() {
        for (command, expected) in corpus::SYNC_CONCERNS_CASES {
            assert_eq!(
                has_sync_security_concerns(command),
                *expected,
                "hasSyncSecurityConcerns({command:?})",
            );
        }
        assert_eq!(corpus::SYNC_CONCERNS_CASES.len(), 23);
    }

    /// The `CMDLET_ALLOWLIST` size, re-pinned from this capture (the existing
    /// test pins 85 from `.tmp-ps-val-probe`; both must agree), plus the real
    /// accounting rule for read-only rows.
    ///
    /// The original version of this test asserted every command name of every
    /// read-only row is an allowlist key. That premise is false, and legacy
    /// proves it — `src/tools/PowerShellTool/readOnlyValidation.ts:1285`:
    ///
    /// ```text
    ///     if (isSafeOutputCommand(cmd.name) && cmd.args.length === 0) { continue }
    /// ```
    ///
    /// inside the *tail* loop (`for (let i = 1; ...)`, `:1272`). A pipeline tail
    /// can therefore be read-allowed WITHOUT an allowlist entry. `out-null` is
    /// precisely that case: probed live, `hasOwn(CMDLET_ALLOWLIST,'out-null')`
    /// is `false` while `isSafeOutputCommand('Out-Null')` is `true`, and legacy
    /// still returns `isReadOnlyCommand(...) == true` for the captured row. The
    /// guarantee survives intact, restated as the loop legacy actually runs:
    /// head must be allowlisted, each tail must be allowlisted OR a zero-arg
    /// safe-output name that is not `nameType: 'application'`.
    #[test]
    fn allowlist_size_agrees_with_both_captures() {
        assert_eq!(cmdlet_allowlist().len(), 85);
        // The exception path this test used to deny the existence of.
        assert!(
            lookup_allowlist("out-null").is_none(),
            "`out-null` must NOT be an allowlist key: adding it would make a \
             bare `Out-Null` head auto-allow, where legacy returns false"
        );
        assert!(is_safe_output_command("Out-Null"));

        let mut allowlist_probes = 0usize;
        let mut rows_using_safe_tail = 0usize;
        for case in corpus::PS_CASES {
            if !case.read_only {
                continue;
            }
            let parsed = corpus::parsed_of(case.parsed_json);
            let mut safe_tail = false;
            for pipeline in crate::tools::powershell_ast::get_pipeline_segments(&parsed) {
                for (i, cmd) in pipeline.commands.iter().enumerate() {
                    let accounted = if lookup_allowlist(&cmd.name).is_some() {
                        allowlist_probes += 1;
                        true
                    } else {
                        // Tails only, and the nameType gate runs first.
                        i >= 1
                            && cmd.name_type != "application"
                            && is_safe_output_command(&cmd.name)
                            && cmd.args.is_empty()
                    };
                    assert!(
                        accounted,
                        "{:?} is read-only but command {} ({:?}) is neither \
                         allowlisted nor a zero-arg safe-output tail",
                        case.command, i, cmd.name,
                    );
                    if i >= 1 && lookup_allowlist(&cmd.name).is_none() {
                        safe_tail = true;
                    }
                }
            }
            if safe_tail {
                rows_using_safe_tail += 1;
            }
        }
        assert!(
            allowlist_probes > 40,
            "expected many allowlist probes, got {allowlist_probes}"
        );
        // The safe-output-tail branch must be exercised by the corpus, or the
        // restated rule above is vacuous and would pass with a wrong head rule.
        assert!(
            rows_using_safe_tail >= 1,
            "corpus lost the read-only rows that auto-allow on a safe-output tail"
        );
        assert!(
            corpus::PS_CASES.iter().any(|c| c.command
                == "Get-ChildItem -Recurse -Force . 2>$null | Out-Null"
                && c.read_only),
            "the row that disproved the original premise must stay in the corpus"
        );
    }
}
