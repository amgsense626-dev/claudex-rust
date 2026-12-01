/// Keep the independently captured page intact. Amend only the exact help lines
/// declared for the native binary, including its executable name.
pub(super) fn top_level() -> String {
    let mut page = include_str!("../golden/fast100/legacy_help.txt").replace("\r\n", "\n");
    for line in include_str!("../golden/differential/known_divergences.tsv").lines() {
        let Some(row) = line.strip_prefix("help\tstdout\t") else {
            continue;
        };
        let mut fields = row.split('\t');
        let old = fields.next().expect("legacy text");
        let new = fields.next().expect("native text");
        assert_eq!(
            page.lines().filter(|l| *l == old).count(),
            1,
            "stale help row: {old}"
        );
        page = page.replacen(old, new, 1);
    }
    page
}
