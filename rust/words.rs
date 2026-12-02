//! Random word-slug generator — port of `src/utils/words.ts`.
//!
//! Legacy source: 800 lines, of which three literal word tables are the bulk
//! (ADJECTIVES `src/utils/words.ts:9`, NOUNS `src/utils/words.ts:235`, VERBS
//! `src/utils/words.ts:652`) plus the two exported builders at
//! `src/utils/words.ts:785` and `src/utils/words.ts:796`.
//!
//! Parity notes, all measured against the legacy file with bun (see
//! `.tmp-laneV-probe/probe.ts`):
//! - Table lengths are 219/409/109
//!   (adjectives/nouns/verbs) and contain DUPLICATE spellings
//!   (`cozy`, `eager`, `elegant`, `pebble`, `pearl`). Order is therefore load-bearing:
//!   index -> word is pinned exhaustively, not approximately.
//! - Every entry is `[a-z]+` only, so no word can introduce a stray `-` separator.
//! - The draw is one big-endian uint32 per picked word, folded with `% len`
//!   (`src/utils/words.ts:767`). This module injects the randomness instead of
//!   calling `crypto.randomBytes` so the builders are pure and testable.

/// One big-endian uint32 draw, mirroring the `randomBytes(4).readUInt32BE(0)` of
/// `src/utils/words.ts:767`. Each word the slug builders pick consumes exactly one call.
pub trait Rng {
    fn next_u32(&mut self) -> u32;
}

impl<F: FnMut() -> u32> Rng for F {
    fn next_u32(&mut self) -> u32 {
        self()
    }
}

/// The production draw source: one big-endian uint32 from the OS, matching
/// `crypto.randomBytes(4).readUInt32BE(0)` (`src/utils/words.ts:767`). If the
/// OS source fails, the low 32 bits of the clock keep slug generation working
/// rather than panicking; the fallback is only a uniqueness aid, never security.
pub struct SystemRng;

impl Rng for SystemRng {
    fn next_u32(&mut self) -> u32 {
        let mut bytes = [0u8; 4];
        if getrandom::fill(&mut bytes).is_ok() {
            return u32::from_be_bytes(bytes);
        }
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos() as u32)
            .unwrap_or(0)
    }
}

/// A scripted, deterministic draw sequence — for tests and callers that want to
/// reproduce a slug. Consumes draws in order; panics if the builder asks for more
/// draws than were scripted, which is itself a parity assertion.
pub struct ScriptedRng<'a> {
    draws: &'a [u32],
    next: usize,
}

impl<'a> ScriptedRng<'a> {
    pub fn new(draws: &'a [u32]) -> Self {
        Self { draws, next: 0 }
    }
}

impl Rng for ScriptedRng<'_> {
    fn next_u32(&mut self) -> u32 {
        let v = self
            .draws
            .get(self.next)
            .copied()
            .expect("ScriptedRng ran dry: the slug builder consumed more draws than scripted");
        self.next += 1;
        v
    }
}

/// Adjectives — `src/utils/words.ts:9` (`const ADJECTIVES`). Verbatim order and contents.
pub const ADJECTIVES: [&str; 219] = [
    "abundant",
    "ancient",
    "bright",
    "calm",
    "cheerful",
    "clever",
    "cozy",
    "curious",
    "dapper",
    "dazzling",
    "deep",
    "delightful",
    "eager",
    "elegant",
    "enchanted",
    "fancy",
    "fluffy",
    "gentle",
    "gleaming",
    "golden",
    "graceful",
    "happy",
    "hidden",
    "humble",
    "jolly",
    "joyful",
    "keen",
    "kind",
    "lively",
    "lovely",
    "lucky",
    "luminous",
    "magical",
    "majestic",
    "mellow",
    "merry",
    "mighty",
    "misty",
    "noble",
    "peaceful",
    "playful",
    "polished",
    "precious",
    "proud",
    "quiet",
    "quirky",
    "radiant",
    "rosy",
    "serene",
    "shiny",
    "silly",
    "sleepy",
    "smooth",
    "snazzy",
    "snug",
    "snuggly",
    "soft",
    "sparkling",
    "spicy",
    "splendid",
    "sprightly",
    "starry",
    "steady",
    "sunny",
    "swift",
    "tender",
    "tidy",
    "toasty",
    "tranquil",
    "twinkly",
    "valiant",
    "vast",
    "velvet",
    "vivid",
    "warm",
    "whimsical",
    "wild",
    "wise",
    "witty",
    "wondrous",
    "zany",
    "zesty",
    "zippy",
    "breezy",
    "bubbly",
    "buzzing",
    "cheeky",
    "cosmic",
    "cozy",
    "crispy",
    "crystalline",
    "cuddly",
    "drifting",
    "dreamy",
    "effervescent",
    "ethereal",
    "fizzy",
    "flickering",
    "floating",
    "floofy",
    "fluttering",
    "foamy",
    "frolicking",
    "fuzzy",
    "giggly",
    "glimmering",
    "glistening",
    "glittery",
    "glowing",
    "goofy",
    "groovy",
    "harmonic",
    "hazy",
    "humming",
    "iridescent",
    "jaunty",
    "jazzy",
    "jiggly",
    "melodic",
    "moonlit",
    "mossy",
    "nifty",
    "peppy",
    "prancy",
    "purrfect",
    "purring",
    "quizzical",
    "rippling",
    "rustling",
    "shimmering",
    "shimmying",
    "snappy",
    "snoopy",
    "squishy",
    "swirling",
    "ticklish",
    "tingly",
    "twinkling",
    "velvety",
    "wiggly",
    "wobbly",
    "woolly",
    "zazzy",
    "abstract",
    "adaptive",
    "agile",
    "async",
    "atomic",
    "binary",
    "cached",
    "compiled",
    "composed",
    "compressed",
    "concurrent",
    "cryptic",
    "curried",
    "declarative",
    "delegated",
    "distributed",
    "dynamic",
    "eager",
    "elegant",
    "encapsulated",
    "enumerated",
    "eventual",
    "expressive",
    "federated",
    "functional",
    "generic",
    "greedy",
    "hashed",
    "idempotent",
    "immutable",
    "imperative",
    "indexed",
    "inherited",
    "iterative",
    "lazy",
    "lexical",
    "linear",
    "linked",
    "logical",
    "memoized",
    "modular",
    "mutable",
    "nested",
    "optimized",
    "parallel",
    "parsed",
    "partitioned",
    "piped",
    "polymorphic",
    "pure",
    "reactive",
    "recursive",
    "refactored",
    "reflective",
    "replicated",
    "resilient",
    "robust",
    "scalable",
    "sequential",
    "serialized",
    "sharded",
    "sorted",
    "staged",
    "stateful",
    "stateless",
    "streamed",
    "structured",
    "synchronous",
    "synthetic",
    "temporal",
    "transient",
    "typed",
    "unified",
    "validated",
    "vectorized",
    "virtual",
];

/// Nouns — `src/utils/words.ts:235` (`const NOUNS`). Verbatim order and contents.
pub const NOUNS: [&str; 409] = [
    "aurora",
    "avalanche",
    "blossom",
    "breeze",
    "brook",
    "bubble",
    "canyon",
    "cascade",
    "cloud",
    "clover",
    "comet",
    "coral",
    "cosmos",
    "creek",
    "crescent",
    "crystal",
    "dawn",
    "dewdrop",
    "dusk",
    "eclipse",
    "ember",
    "feather",
    "fern",
    "firefly",
    "flame",
    "flurry",
    "fog",
    "forest",
    "frost",
    "galaxy",
    "garden",
    "glacier",
    "glade",
    "grove",
    "harbor",
    "horizon",
    "island",
    "lagoon",
    "lake",
    "leaf",
    "lightning",
    "meadow",
    "meteor",
    "mist",
    "moon",
    "moonbeam",
    "mountain",
    "nebula",
    "nova",
    "ocean",
    "orbit",
    "pebble",
    "petal",
    "pine",
    "planet",
    "pond",
    "puddle",
    "quasar",
    "rain",
    "rainbow",
    "reef",
    "ripple",
    "river",
    "shore",
    "sky",
    "snowflake",
    "spark",
    "spring",
    "star",
    "stardust",
    "starlight",
    "storm",
    "stream",
    "summit",
    "sun",
    "sunbeam",
    "sunrise",
    "sunset",
    "thunder",
    "tide",
    "twilight",
    "valley",
    "volcano",
    "waterfall",
    "wave",
    "willow",
    "wind",
    "alpaca",
    "axolotl",
    "badger",
    "bear",
    "beaver",
    "bee",
    "bird",
    "bumblebee",
    "bunny",
    "cat",
    "chipmunk",
    "crab",
    "crane",
    "deer",
    "dolphin",
    "dove",
    "dragon",
    "dragonfly",
    "duckling",
    "eagle",
    "elephant",
    "falcon",
    "finch",
    "flamingo",
    "fox",
    "frog",
    "giraffe",
    "goose",
    "hamster",
    "hare",
    "hedgehog",
    "hippo",
    "hummingbird",
    "jellyfish",
    "kitten",
    "koala",
    "ladybug",
    "lark",
    "lemur",
    "llama",
    "lobster",
    "lynx",
    "manatee",
    "meerkat",
    "moth",
    "narwhal",
    "newt",
    "octopus",
    "otter",
    "owl",
    "panda",
    "parrot",
    "peacock",
    "pelican",
    "penguin",
    "phoenix",
    "piglet",
    "platypus",
    "pony",
    "porcupine",
    "puffin",
    "puppy",
    "quail",
    "quokka",
    "rabbit",
    "raccoon",
    "raven",
    "robin",
    "salamander",
    "seahorse",
    "seal",
    "sloth",
    "snail",
    "sparrow",
    "sphinx",
    "squid",
    "squirrel",
    "starfish",
    "swan",
    "tiger",
    "toucan",
    "turtle",
    "unicorn",
    "walrus",
    "whale",
    "wolf",
    "wombat",
    "wren",
    "yeti",
    "zebra",
    "acorn",
    "anchor",
    "balloon",
    "beacon",
    "biscuit",
    "blanket",
    "bonbon",
    "book",
    "boot",
    "cake",
    "candle",
    "candy",
    "castle",
    "charm",
    "clock",
    "cocoa",
    "cookie",
    "crayon",
    "crown",
    "cupcake",
    "donut",
    "dream",
    "fairy",
    "fiddle",
    "flask",
    "flute",
    "fountain",
    "gadget",
    "gem",
    "gizmo",
    "globe",
    "goblet",
    "hammock",
    "harp",
    "haven",
    "hearth",
    "honey",
    "journal",
    "kazoo",
    "kettle",
    "key",
    "kite",
    "lantern",
    "lemon",
    "lighthouse",
    "locket",
    "lollipop",
    "mango",
    "map",
    "marble",
    "marshmallow",
    "melody",
    "mitten",
    "mochi",
    "muffin",
    "music",
    "nest",
    "noodle",
    "oasis",
    "origami",
    "pancake",
    "parasol",
    "peach",
    "pearl",
    "pebble",
    "pie",
    "pillow",
    "pinwheel",
    "pixel",
    "pizza",
    "plum",
    "popcorn",
    "pretzel",
    "prism",
    "pudding",
    "pumpkin",
    "puzzle",
    "quiche",
    "quill",
    "quilt",
    "riddle",
    "rocket",
    "rose",
    "scone",
    "scroll",
    "shell",
    "sketch",
    "snowglobe",
    "sonnet",
    "sparkle",
    "spindle",
    "sprout",
    "sundae",
    "swing",
    "taco",
    "teacup",
    "teapot",
    "thimble",
    "toast",
    "token",
    "tome",
    "tower",
    "treasure",
    "treehouse",
    "trinket",
    "truffle",
    "tulip",
    "umbrella",
    "waffle",
    "wand",
    "whisper",
    "whistle",
    "widget",
    "wreath",
    "zephyr",
    "abelson",
    "adleman",
    "aho",
    "allen",
    "babbage",
    "bachman",
    "backus",
    "barto",
    "bengio",
    "bentley",
    "blum",
    "boole",
    "brooks",
    "catmull",
    "cerf",
    "cherny",
    "church",
    "clarke",
    "cocke",
    "codd",
    "conway",
    "cook",
    "corbato",
    "cray",
    "curry",
    "dahl",
    "diffie",
    "dijkstra",
    "dongarra",
    "eich",
    "emerson",
    "engelbart",
    "feigenbaum",
    "floyd",
    "gosling",
    "graham",
    "gray",
    "hamming",
    "hanrahan",
    "hartmanis",
    "hejlsberg",
    "hellman",
    "hennessy",
    "hickey",
    "hinton",
    "hoare",
    "hollerith",
    "hopcroft",
    "hopper",
    "iverson",
    "kahan",
    "kahn",
    "karp",
    "kay",
    "kernighan",
    "knuth",
    "kurzweil",
    "lamport",
    "lampson",
    "lecun",
    "lerdorf",
    "liskov",
    "lovelace",
    "matsumoto",
    "mccarthy",
    "metcalfe",
    "micali",
    "milner",
    "minsky",
    "moler",
    "moore",
    "naur",
    "neumann",
    "newell",
    "nygaard",
    "papert",
    "parnas",
    "pascal",
    "patterson",
    "pearl",
    "perlis",
    "pike",
    "pnueli",
    "rabin",
    "reddy",
    "ritchie",
    "rivest",
    "rossum",
    "russell",
    "scott",
    "sedgewick",
    "shamir",
    "shannon",
    "sifakis",
    "simon",
    "stallman",
    "stearns",
    "steele",
    "stonebraker",
    "stroustrup",
    "sutherland",
    "sutton",
    "tarjan",
    "thacker",
    "thompson",
    "torvalds",
    "turing",
    "ullman",
    "valiant",
    "wadler",
    "wall",
    "wigderson",
    "wilkes",
    "wilkinson",
    "wirth",
    "wozniak",
    "yao",
];

/// Verbs — `src/utils/words.ts:652` (`const VERBS`). Verbatim order and contents.
pub const VERBS: [&str; 109] = [
    "baking",
    "beaming",
    "booping",
    "bouncing",
    "brewing",
    "bubbling",
    "chasing",
    "churning",
    "coalescing",
    "conjuring",
    "cooking",
    "crafting",
    "crunching",
    "cuddling",
    "dancing",
    "dazzling",
    "discovering",
    "doodling",
    "dreaming",
    "drifting",
    "enchanting",
    "exploring",
    "finding",
    "floating",
    "fluttering",
    "foraging",
    "forging",
    "frolicking",
    "gathering",
    "giggling",
    "gliding",
    "greeting",
    "growing",
    "hatching",
    "herding",
    "honking",
    "hopping",
    "hugging",
    "humming",
    "imagining",
    "inventing",
    "jingling",
    "juggling",
    "jumping",
    "kindling",
    "knitting",
    "launching",
    "leaping",
    "mapping",
    "marinating",
    "meandering",
    "mixing",
    "moseying",
    "munching",
    "napping",
    "nibbling",
    "noodling",
    "orbiting",
    "painting",
    "percolating",
    "petting",
    "plotting",
    "pondering",
    "popping",
    "prancing",
    "purring",
    "puzzling",
    "questing",
    "riding",
    "roaming",
    "rolling",
    "sauteeing",
    "scribbling",
    "seeking",
    "shimmying",
    "singing",
    "skipping",
    "sleeping",
    "snacking",
    "sniffing",
    "snuggling",
    "soaring",
    "sparking",
    "spinning",
    "splashing",
    "sprouting",
    "squishing",
    "stargazing",
    "stirring",
    "strolling",
    "swimming",
    "swinging",
    "tickling",
    "tinkering",
    "toasting",
    "tumbling",
    "twirling",
    "waddling",
    "wandering",
    "watching",
    "weaving",
    "whistling",
    "wibbling",
    "wiggling",
    "wishing",
    "wobbling",
    "wondering",
    "yawning",
    "zooming",
];

/// `randomInt(max)` — `src/utils/words.ts:767`: one uint32 draw folded with `% max`.
///
/// This is a bias-y modulo fold and legacy is bias-y the same way; the port keeps the
/// fold rather than a rejection sampler, because parity of output for a given draw is
/// the contract here.
fn random_int(max: usize, rng: &mut dyn Rng) -> usize {
    let value = rng.next_u32();
    (value as usize) % max
}

/// `pickRandom` — `src/utils/words.ts:777`.
fn pick_random<'a>(table: &'a [&'a str], rng: &mut dyn Rng) -> &'a str {
    let idx = random_int(table.len(), rng);
    table[idx]
}

/// `generateWordSlug()` — `src/utils/words.ts:785`: `"adjective-verb-noun"`.
///
/// Consumes exactly three draws, in adjective/verb/noun order.
/// Legacy example: `gleaming-brewing-phoenix`.
pub fn generate_word_slug<R: Rng>(rng: &mut R) -> String {
    let adjective = pick_random(ADJECTIVES.as_slice(), rng);
    let verb = pick_random(VERBS.as_slice(), rng);
    let noun = pick_random(NOUNS.as_slice(), rng);
    format!("{adjective}-{verb}-{noun}")
}

/// `generateShortWordSlug()` — `src/utils/words.ts:796`: `"adjective-noun"`.
///
/// Same first and third slots as the full slug but with NO verb, so it consumes two
/// draws. Legacy example: `cosmic-lighthouse`.
pub fn generate_short_word_slug<R: Rng>(rng: &mut R) -> String {
    let adjective = pick_random(ADJECTIVES.as_slice(), rng);
    let noun = pick_random(NOUNS.as_slice(), rng);
    format!("{adjective}-{noun}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full(draws: &[u32]) -> String {
        generate_word_slug(&mut ScriptedRng::new(draws))
    }
    fn short(draws: &[u32]) -> String {
        generate_short_word_slug(&mut ScriptedRng::new(draws))
    }

    /// Byte-identity pin for the word tables, computed from the tables bun parsed
    /// out of the REAL legacy `src/utils/words.ts` (`.tmp-laneV-probe/legacy.json`).
    /// Digest is FNV-1a 64 over `adjectives.join(',') + '|' + nouns.join(',') +
    /// '|' + verbs.join(',')`, UTF-8. If any entry were reordered, dropped, added,
    /// or respelled, this changes — which is how 737 entries get pinned without
    /// restating them.
    #[test]
    fn tables_match_legacy_byte_for_byte() {
        fn fnv1a64(s: &str) -> u64 {
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in s.as_bytes() {
                h ^= *b as u64;
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
            h
        }
        let canon = format!(
            "{}|{}|{}",
            ADJECTIVES.join(","),
            NOUNS.join(","),
            VERBS.join(",")
        );
        assert_eq!(ADJECTIVES.len(), 219);
        assert_eq!(NOUNS.len(), 409);
        assert_eq!(VERBS.len(), 109);
        assert_eq!(canon.len(), 5588, "canonical table string byte length");
        assert_eq!(
            fnv1a64(&canon),
            0xc691_c743_98dd_1bce_u64,
            "legacy table digest mismatch — word list drifted from src/utils/words.ts"
        );
    }

    /// The tables contain duplicate spellings, so index order is load-bearing.
    #[test]
    fn duplicate_spellings_are_preserved_at_their_legacy_indices() {
        assert_eq!(ADJECTIVES[6], "cozy");
        assert_eq!(ADJECTIVES[88], "cozy");
        assert_eq!(ADJECTIVES[12], "eager");
        assert_eq!(ADJECTIVES[160], "eager");
        assert_eq!(ADJECTIVES[13], "elegant");
        assert_eq!(ADJECTIVES[161], "elegant");
        assert_eq!(NOUNS[51], "pebble");
        assert_eq!(NOUNS[241], "pebble");
        assert_eq!(NOUNS[240], "pearl");
        assert_eq!(NOUNS[371], "pearl");
        assert_eq!(
            VERBS.iter().collect::<std::collections::HashSet<_>>().len(),
            109
        );
    }

    /// `randomInt` is `uint32 % len`, so a draw at or above `len` must fold.
    /// Golden slugs below were produced by running the legacy functions themselves
    /// (`.tmp-laneV-probe/probe.ts`, ONE-CHANGE PROOF printed `true`).
    #[test]
    fn full_slug_pinned_against_legacy_runs() {
        assert_eq!(full(&[0, 1, 2]), "abundant-beaming-blossom");
        assert_eq!(full(&[3, 2, 1]), "calm-booping-avalanche");
        assert_eq!(full(&[218, 108, 408]), "virtual-zooming-yao");
        assert_eq!(full(&[12345, 67890, 24680]), "zesty-tickling-pelican");
        assert_eq!(full(&[1536, 1204, 5326]), "calm-bubbling-clover");
        assert_eq!(full(&[100000, 100000, 100000]), "tingly-leaping-gadget");
        assert_eq!(
            full(&[2147483648, 2147483648, 2147483648]),
            "crispy-tickling-finch"
        );
        assert_eq!(
            full(&[4294967294, 4294967294, 4294967294]),
            "iterative-seeking-kettle"
        );
        assert_eq!(full(&[4294967295, 0, 4294967295]), "lazy-baking-key");
    }

    #[test]
    fn short_slug_pinned_against_legacy_runs() {
        assert_eq!(short(&[0, 0]), "abundant-aurora");
        assert_eq!(short(&[218, 408]), "virtual-yao");
        assert_eq!(short(&[999999, 888888]), "quirky-moth");
        assert_eq!(short(&[4294967295, 4294967295]), "lazy-key");
    }

    /// First valid index (0) and last valid index for every slot, plus the
    /// off-by-one boundary where the fold wraps to 0.
    #[test]
    fn index_boundaries_and_fold_wrap() {
        assert_eq!(full(&[0, 0, 0]), "abundant-baking-aurora");
        assert_eq!(
            full(&[218, 108, 408]),
            "virtual-zooming-yao",
            "last index of each table"
        );
        assert_eq!(
            full(&[219, 109, 409]),
            "abundant-baking-aurora",
            "len of each table folds back to index 0"
        );
        assert_eq!(full(&[219, 219, 219]), "abundant-beaming-lantern");
        assert_eq!(full(&[220, 220, 220]), "ancient-booping-lemon");
        assert_eq!(short(&[219, 219]), "abundant-lantern");
        assert_eq!(short(&[220, 220]), "ancient-lemon");
        assert_eq!(short(&[219 * 3, 409 * 2]), "abundant-aurora");
    }

    /// Exhaustive walk over EVERY index of EVERY table: 737 cases, mirroring the
    /// legacy walk the probe ran (it reported `mismatches: 0`).
    #[test]
    fn every_index_maps_to_its_table_entry() {
        for i in 0..ADJECTIVES.len() {
            assert_eq!(
                full(&[i as u32, 0, 0]),
                format!("{}-{}-{}", ADJECTIVES[i], VERBS[0], NOUNS[0]),
                "adjective index {i}"
            );
        }
        for i in 0..VERBS.len() {
            assert_eq!(
                full(&[0, i as u32, 0]),
                format!("{}-{}-{}", ADJECTIVES[0], VERBS[i], NOUNS[0]),
                "verb index {i}"
            );
        }
        for i in 0..NOUNS.len() {
            assert_eq!(
                full(&[0, 0, i as u32]),
                format!("{}-{}-{}", ADJECTIVES[0], VERBS[0], NOUNS[i]),
                "noun index {i}"
            );
        }
        for i in 0..ADJECTIVES.len() {
            assert_eq!(
                short(&[i as u32, 0]),
                format!("{}-{}", ADJECTIVES[i], NOUNS[0]),
                "short adjective index {i}"
            );
        }
        for i in 0..NOUNS.len() {
            assert_eq!(
                short(&[0, i as u32]),
                format!("{}-{}", ADJECTIVES[0], NOUNS[i]),
                "short noun index {i}"
            );
        }
    }

    /// Separator and casing rules, read off the legacy output shape.
    #[test]
    fn separator_and_casing_rules() {
        let s = full(&[7, 13, 21]);
        assert_eq!(s, "curious-cuddling-feather");
        assert_eq!(s.split('-').count(), 3);
        assert_eq!(s.matches('-').count(), 2);
        assert_eq!(s, s.to_ascii_lowercase(), "legacy never uppercases");
        assert_eq!(s, s.trim(), "no padding in the template literal");
        assert_eq!(short(&[7, 21]), "curious-feather");
        assert_eq!(short(&[7, 21]).matches('-').count(), 1);
        // No word in any table contains a hyphen or non-lowercase-ascii char, so
        // `-` is always exactly the separator: 2 splits for full, 1 for short.
        for w in ADJECTIVES.iter().chain(NOUNS.iter()).chain(VERBS.iter()) {
            assert!(
                w.bytes().all(|b| b.is_ascii_lowercase()),
                "unexpected word {w:?} would break the separator rule"
            );
        }
    }

    /// Length rules: shortest/longest slug the tables can yield, per the legacy
    /// minimum and maximum word lengths (adj 4..12, verb 6..11, noun 3..11).
    #[test]
    fn length_bounds() {
        let max_adj = ADJECTIVES.iter().map(|w| w.len()).max().unwrap();
        let max_verb = VERBS.iter().map(|w| w.len()).max().unwrap();
        let max_noun = NOUNS.iter().map(|w| w.len()).max().unwrap();
        assert_eq!((max_adj, max_verb, max_noun), (12, 11, 11));
        assert!(ADJECTIVES.contains(&"effervescent"));
        assert!(VERBS.contains(&"percolating"));
        assert!(NOUNS.contains(&"hummingbird"));
        assert_eq!(
            max_adj + max_verb + max_noun + 2,
            36,
            "full slug max length = 12+11+11+2 separators"
        );
        assert_eq!("effervescent-percolating-hummingbird".len(), 36);
        let min_full = ADJECTIVES.iter().map(|w| w.len()).min().unwrap()
            + VERBS.iter().map(|w| w.len()).min().unwrap()
            + NOUNS.iter().map(|w| w.len()).min().unwrap()
            + 2;
        assert_eq!(min_full, 4 + 6 + 3 + 2);
    }

    /// The one structural difference between the two builders: `short` has no verb
    /// slot at all, and consumes two draws rather than three.
    #[test]
    fn short_omits_the_verb_slot_and_consumes_fewer_draws() {
        assert_eq!(full(&[0, 1, 2]), "abundant-beaming-blossom");
        assert_eq!(short(&[0, 2]), "abundant-blossom");
        assert!(!short(&[0, 2]).contains(VERBS[1]));
        // Two identical draws -> no verb word can ever appear given the same indices:
        let s = short(&[5, 5]);
        let parts: Vec<&str> = s.split('-').collect();
        assert_eq!(parts.len(), 2);
        assert!(ADJECTIVES.contains(&parts[0]));
        assert!(NOUNS.contains(&parts[1]));
    }

    /// ScriptedRng overruns loudly rather than silently reusing a draw.
    #[test]
    #[should_panic(expected = "ran dry")]
    fn a_short_slug_asked_of_a_two_draw_rng_still_works_but_full_needs_three() {
        // full() with only two draws must panic -> proves the draw count is 3 vs 2.
        let _ = short(&[0, 0]);
        let _ = full(&[0, 0]);
    }

    /// A closure can be used as an `Rng`, i.e. randomness is genuinely injected.
    #[test]
    fn rng_is_injected_not_global() {
        let mut counter = 0u32;
        let mut draw = || {
            let v = counter;
            counter += 1;
            v
        };
        let slug = generate_word_slug(&mut draw);
        assert_eq!(slug, "abundant-beaming-blossom");
        assert_eq!(counter, 3, "three draws consumed");
        let mut c2 = 0u32;
        let mut draw2 = || {
            let v = c2;
            c2 += 1;
            v
        };
        let s2 = generate_short_word_slug(&mut draw2);
        assert_eq!(s2, "abundant-avalanche");
        assert_eq!(c2, 2, "two draws consumed");
    }
}
