//! The busy footer's verb table — generated, do not edit by hand.
//!
//! Produced by `scripts/gen-spinner-verbs.py` from
//! `src/constants/spinnerVerbs.ts` (`SPINNER_VERBS`), which is what legacy's
//! `Spinner.tsx:166` samples once per mount to build the footer message. The
//! table is generated rather than transcribed because it contains non-ASCII
//! entries (`Flambéing`, `Sautéing`) and an apostrophe (`Beboppin'`), and this
//! repository has lost bytes to hand-copying them on a codepage-936 box.
//!
//! Source of truth: src/constants/spinnerVerbs.ts: 16
//! Entries: 187

/// `SPINNER_VERBS` — the defaults branch of legacy's `getSpinnerVerbs()`
/// (`src/constants/spinnerVerbs.ts:3-16`). `getSpinnerVerbs` may append or
/// replace these with `settings.spinnerVerbs`; that merge is ported in
/// `tty::ui::spinner_verbs_from_settings`, which falls back to this list whenever
/// a settings branch yields nothing (`spinnerVerbs.ts:6-11`).
pub(crate) const SPINNER_VERBS: [&str; 187] = [
    "Accomplishing",
    "Actioning",
    "Actualizing",
    "Architecting",
    "Baking",
    "Beaming",
    "Beboppin'",
    "Befuddling",
    "Billowing",
    "Blanching",
    "Bloviating",
    "Boogieing",
    "Boondoggling",
    "Booping",
    "Bootstrapping",
    "Brewing",
    "Bunning",
    "Burrowing",
    "Calculating",
    "Canoodling",
    "Caramelizing",
    "Cascading",
    "Catapulting",
    "Cerebrating",
    "Channeling",
    "Channelling",
    "Choreographing",
    "Churning",
    "Clauding",
    "Coalescing",
    "Cogitating",
    "Combobulating",
    "Composing",
    "Computing",
    "Concocting",
    "Considering",
    "Contemplating",
    "Cooking",
    "Crafting",
    "Creating",
    "Crunching",
    "Crystallizing",
    "Cultivating",
    "Deciphering",
    "Deliberating",
    "Determining",
    "Dilly-dallying",
    "Discombobulating",
    "Doing",
    "Doodling",
    "Drizzling",
    "Ebbing",
    "Effecting",
    "Elucidating",
    "Embellishing",
    "Enchanting",
    "Envisioning",
    "Evaporating",
    "Fermenting",
    "Fiddle-faddling",
    "Finagling",
    "Flambéing",
    "Flibbertigibbeting",
    "Flowing",
    "Flummoxing",
    "Fluttering",
    "Forging",
    "Forming",
    "Frolicking",
    "Frosting",
    "Gallivanting",
    "Galloping",
    "Garnishing",
    "Generating",
    "Gesticulating",
    "Germinating",
    "Gitifying",
    "Grooving",
    "Gusting",
    "Harmonizing",
    "Hashing",
    "Hatching",
    "Herding",
    "Honking",
    "Hullaballooing",
    "Hyperspacing",
    "Ideating",
    "Imagining",
    "Improvising",
    "Incubating",
    "Inferring",
    "Infusing",
    "Ionizing",
    "Jitterbugging",
    "Julienning",
    "Kneading",
    "Leavening",
    "Levitating",
    "Lollygagging",
    "Manifesting",
    "Marinating",
    "Meandering",
    "Metamorphosing",
    "Misting",
    "Moonwalking",
    "Moseying",
    "Mulling",
    "Mustering",
    "Musing",
    "Nebulizing",
    "Nesting",
    "Newspapering",
    "Noodling",
    "Nucleating",
    "Orbiting",
    "Orchestrating",
    "Osmosing",
    "Perambulating",
    "Percolating",
    "Perusing",
    "Philosophising",
    "Photosynthesizing",
    "Pollinating",
    "Pondering",
    "Pontificating",
    "Pouncing",
    "Precipitating",
    "Prestidigitating",
    "Processing",
    "Proofing",
    "Propagating",
    "Puttering",
    "Puzzling",
    "Quantumizing",
    "Razzle-dazzling",
    "Razzmatazzing",
    "Recombobulating",
    "Reticulating",
    "Roosting",
    "Ruminating",
    "Sautéing",
    "Scampering",
    "Schlepping",
    "Scurrying",
    "Seasoning",
    "Shenaniganing",
    "Shimmying",
    "Simmering",
    "Skedaddling",
    "Sketching",
    "Slithering",
    "Smooshing",
    "Sock-hopping",
    "Spelunking",
    "Spinning",
    "Sprouting",
    "Stewing",
    "Sublimating",
    "Swirling",
    "Swooping",
    "Symbioting",
    "Synthesizing",
    "Tempering",
    "Thinking",
    "Thundering",
    "Tinkering",
    "Tomfoolering",
    "Topsy-turvying",
    "Transfiguring",
    "Transmuting",
    "Twisting",
    "Undulating",
    "Unfurling",
    "Unravelling",
    "Vibing",
    "Waddling",
    "Wandering",
    "Warping",
    "Whatchamacalliting",
    "Whirlpooling",
    "Whirring",
    "Whisking",
    "Wibbling",
    "Working",
    "Wrangling",
    "Zesting",
    "Zigzagging",
];

#[cfg(test)]
mod tests {
    use super::SPINNER_VERBS;

    /// Guards the generator, not the footer: a table that silently lost or gained
    /// an entry changes what the spinner says without any test of the row itself
    /// noticing. The three named members are the ones a transcription gets wrong —
    /// two accents and an apostrophe.
    #[test]
    fn spinner_verbs_table_keeps_its_generated_shape() {
        assert_eq!(
            SPINNER_VERBS.len(),
            187,
            "table length drifted from what scripts/gen-spinner-verbs.py produces"
        );
        assert_eq!(SPINNER_VERBS[0], "Accomplishing");
        assert_eq!(SPINNER_VERBS[186], "Zigzagging");
        assert!(SPINNER_VERBS.contains(&"Flambéing"), "accented entry lost");
        assert!(SPINNER_VERBS.contains(&"Sautéing"), "accented entry lost");
        assert!(SPINNER_VERBS.contains(&"Beboppin'"), "escaped entry lost");
        assert_eq!(
            SPINNER_VERBS
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            SPINNER_VERBS.len(),
            "the table has a duplicate"
        );
        // The port's old footer literal was lowercase `working…`, which appears
        // nowhere in legacy. If it ever creeps in, the footer regains a word that
        // is not a sampled verb.
        assert!(
            !SPINNER_VERBS.contains(&"working"),
            "the footer's invented lowercase literal must not enter the verb table"
        );
    }

    /// The table is a copy, so check it against the original at compile time:
    /// re-parse `SPINNER_VERBS` out of the TypeScript and compare entry by entry,
    /// in order. Length-and-endpoints assertions can be satisfied by a table that
    /// lost one verb and gained another; this cannot.
    ///
    /// `include_str!` of a `src/` file into a `rust/` test is this crate's existing
    /// way of asking the TypeScript what it says (`tty.rs`'s
    /// `the_busy_frame_is_wired_into_both_production_paint_paths` includes a `.rs`
    /// source the same way).
    #[test]
    fn spinner_verbs_table_still_equals_the_typescript_it_was_generated_from() {
        const LEGACY: &str = include_str!("../../src/constants/spinnerVerbs.ts");
        let start = LEGACY
            .find("export const SPINNER_VERBS")
            .expect("the TypeScript declaration was renamed");
        let tail = &LEGACY[start..];
        let open = tail.find('[').expect("no opening bracket");
        // `close` is an index into `tail`, not into `tail[open..]` — adding `open`
        // twice is how the slice below ran off the end of the file.
        let close = open + tail[open..].find(']').expect("the array never closes");
        let parsed: Vec<String> = tail[open + 1..close]
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("//"))
            .map(|line| {
                let quote = line.chars().next().expect("empty entry");
                assert!(quote == '\'' || quote == '"', "unparsed entry: {line}");
                let end = line[1..]
                    .rfind(quote)
                    .unwrap_or_else(|| panic!("unterminated string: {line}"));
                let inner = &line[1..1 + end];
                inner.replace("\\'", "'").replace("\\\"", "\"")
            })
            .collect();
        let expected: Vec<String> = SPINNER_VERBS
            .iter()
            .map(|verb| (*verb).to_string())
            .collect();
        assert_eq!(
            parsed.len(),
            expected.len(),
            "the TypeScript holds {} verbs, the generated Rust table {} — re-run \
             scripts/gen-spinner-verbs.py",
            parsed.len(),
            expected.len()
        );
        // Element-wise, so a failure names the position that drifted rather than
        // dumping 187 strings.
        for (index, (from_typescript, in_rust)) in parsed.iter().zip(expected.iter()).enumerate() {
            assert_eq!(
                from_typescript, in_rust,
                "entry {index} differs — the checked-in table is no longer what \
                 src/constants/spinnerVerbs.ts says"
            );
        }
    }
}
