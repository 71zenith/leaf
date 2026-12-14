/// Sorted table of common irregular English verb forms, nouns, and comparatives.
/// Must remain sorted lexicographically by the inflected form (index 0) for `binary_search`.
const IRREGULAR_FORMS: &[(&str, &str, &str)] = &[
    ("am", "be", "present"),
    ("are", "be", "present"),
    ("arisen", "arise", "past participle"),
    ("arose", "arise", "past"),
    ("ate", "eat", "past"),
    ("awoke", "awake", "past"),
    ("awoken", "awake", "past participle"),
    ("bade", "bid", "past"),
    ("beaten", "beat", "past participle"),
    ("became", "become", "past"),
    ("been", "be", "past participle"),
    ("began", "begin", "past"),
    ("begun", "begin", "past participle"),
    ("bent", "bend", "past"),
    ("best", "good", "superlative"),
    ("better", "good", "comparative"),
    ("bidden", "bid", "past participle"),
    ("bit", "bite", "past"),
    ("bitten", "bite", "past participle"),
    ("bled", "bleed", "past"),
    ("blew", "blow", "past"),
    ("blown", "blow", "past participle"),
    ("born", "bear", "past participle"),
    ("borne", "bear", "past participle"),
    ("bought", "buy", "past"),
    ("bound", "bind", "past"),
    ("bred", "breed", "past"),
    ("broke", "break", "past"),
    ("broken", "break", "past participle"),
    ("brought", "bring", "past"),
    ("built", "build", "past"),
    ("burnt", "burn", "past"),
    ("came", "come", "past"),
    ("caught", "catch", "past"),
    ("children", "child", "plural"),
    ("chose", "choose", "past"),
    ("chosen", "choose", "past participle"),
    ("clung", "cling", "past"),
    ("crept", "creep", "past"),
    ("dealt", "deal", "past"),
    ("did", "do", "past"),
    ("does", "do", "present"),
    ("done", "do", "past participle"),
    ("drank", "drink", "past"),
    ("drawn", "draw", "past participle"),
    ("dreamt", "dream", "past"),
    ("drew", "draw", "past"),
    ("driven", "drive", "past participle"),
    ("drove", "drive", "past"),
    ("drunk", "drink", "past participle"),
    ("dug", "dig", "past"),
    ("dwelt", "dwell", "past"),
    ("eaten", "eat", "past participle"),
    ("fallen", "fall", "past participle"),
    ("fed", "feed", "past"),
    ("feet", "foot", "plural"),
    ("fell", "fall", "past"),
    ("felt", "feel", "past"),
    ("fled", "flee", "past"),
    ("flew", "fly", "past"),
    ("flung", "fling", "past"),
    ("flown", "fly", "past participle"),
    ("forbade", "forbid", "past"),
    ("forbidden", "forbid", "past participle"),
    ("forgave", "forgive", "past"),
    ("forgiven", "forgive", "past participle"),
    ("forgot", "forget", "past"),
    ("forgotten", "forget", "past participle"),
    ("forsaken", "forsake", "past participle"),
    ("forsook", "forsake", "past"),
    ("fought", "fight", "past"),
    ("found", "find", "past"),
    ("froze", "freeze", "past"),
    ("frozen", "freeze", "past participle"),
    ("further", "far", "comparative"),
    ("furthest", "far", "superlative"),
    ("gave", "give", "past"),
    ("geese", "goose", "plural"),
    ("given", "give", "past participle"),
    ("goes", "go", "present"),
    ("gone", "go", "past participle"),
    ("got", "get", "past"),
    ("gotten", "get", "past participle"),
    ("grew", "grow", "past"),
    ("ground", "grind", "past"),
    ("grown", "grow", "past participle"),
    ("had", "have", "past"),
    ("has", "have", "present"),
    ("heard", "hear", "past"),
    ("held", "hold", "past"),
    ("hid", "hide", "past"),
    ("hidden", "hide", "past participle"),
    ("hung", "hang", "past"),
    ("is", "be", "present"),
    ("kept", "keep", "past"),
    ("knelt", "kneel", "past"),
    ("knew", "know", "past"),
    ("known", "know", "past participle"),
    ("laid", "lay", "past"),
    ("lain", "lie", "past participle"),
    ("lay", "lie", "past"),
    ("leant", "lean", "past"),
    ("leapt", "leap", "past"),
    ("learnt", "learn", "past"),
    ("leaves", "leaf", "plural"),
    ("led", "lead", "past"),
    ("left", "leave", "past"),
    ("lent", "lend", "past"),
    ("less", "little", "comparative"),
    ("lit", "light", "past"),
    ("lives", "life", "plural"),
    ("lost", "lose", "past"),
    ("made", "make", "past"),
    ("meant", "mean", "past"),
    ("men", "man", "plural"),
    ("met", "meet", "past"),
    ("mice", "mouse", "plural"),
    ("mistaken", "mistake", "past participle"),
    ("mistook", "mistake", "past"),
    ("more", "much", "comparative"),
    ("most", "much", "superlative"),
    ("paid", "pay", "past"),
    ("people", "person", "plural"),
    ("ran", "run", "past"),
    ("rang", "ring", "past"),
    ("ridden", "ride", "past participle"),
    ("risen", "rise", "past participle"),
    ("rode", "ride", "past"),
    ("rose", "rise", "past"),
    ("rung", "ring", "past participle"),
    ("said", "say", "past"),
    ("sang", "sing", "past"),
    ("sank", "sink", "past"),
    ("sat", "sit", "past"),
    ("saw", "see", "past"),
    ("seen", "see", "past participle"),
    ("sent", "send", "past"),
    ("shaken", "shake", "past participle"),
    ("shone", "shine", "past"),
    ("shook", "shake", "past"),
    ("shot", "shoot", "past"),
    ("shown", "show", "past participle"),
    ("shrank", "shrink", "past"),
    ("shrunk", "shrink", "past participle"),
    ("slept", "sleep", "past"),
    ("slid", "slide", "past"),
    ("slit", "slit", "past"),
    ("slung", "sling", "past"),
    ("smelt", "smell", "past"),
    ("sold", "sell", "past"),
    ("sought", "seek", "past"),
    ("spelt", "spell", "past"),
    ("spent", "spend", "past"),
    ("spilt", "spill", "past"),
    ("spat", "spit", "past"),
    ("spoke", "speak", "past"),
    ("spoken", "speak", "past participle"),
    ("sprang", "spring", "past"),
    ("sprung", "spring", "past participle"),
    ("spun", "spin", "past"),
    ("stank", "stink", "past"),
    ("stole", "steal", "past"),
    ("stolen", "steal", "past participle"),
    ("stood", "stand", "past"),
    ("strode", "stride", "past"),
    ("struck", "strike", "past"),
    ("strung", "string", "past"),
    ("stuck", "stick", "past"),
    ("stung", "sting", "past"),
    ("stunk", "stink", "past participle"),
    ("sung", "sing", "past participle"),
    ("sunk", "sink", "past participle"),
    ("swam", "swim", "past"),
    ("swore", "swear", "past"),
    ("sworn", "swear", "past participle"),
    ("swum", "swim", "past participle"),
    ("swung", "swing", "past"),
    ("taken", "take", "past participle"),
    ("taught", "teach", "past"),
    ("teeth", "tooth", "plural"),
    ("thought", "think", "past"),
    ("threw", "throw", "past"),
    ("thrown", "throw", "past participle"),
    ("told", "tell", "past"),
    ("took", "take", "past"),
    ("tore", "tear", "past"),
    ("torn", "tear", "past participle"),
    ("understood", "understand", "past"),
    ("was", "be", "past"),
    ("went", "go", "past"),
    ("wept", "weep", "past"),
    ("were", "be", "past"),
    ("wives", "wife", "plural"),
    ("woke", "wake", "past"),
    ("woken", "wake", "past participle"),
    ("women", "woman", "plural"),
    ("won", "win", "past"),
    ("wore", "wear", "past"),
    ("worn", "wear", "past participle"),
    ("worse", "bad", "comparative"),
    ("worst", "bad", "superlative"),
    ("would", "will", "modal"),
    ("wound", "wind", "past"),
    ("wove", "weave", "past"),
    ("woven", "weave", "past participle"),
    ("written", "write", "past participle"),
    ("wrote", "write", "past"),
    ("wrung", "wring", "past"),
];

fn lookup_irregular(word: &str) -> Vec<(&'static str, &'static str)> {
    let mut out = Vec::new();
    let idx = IRREGULAR_FORMS.partition_point(|&(k, _, _)| k < word);
    let mut i = idx;
    while i < IRREGULAR_FORMS.len() && IRREGULAR_FORMS[i].0 == word {
        out.push((IRREGULAR_FORMS[i].1, IRREGULAR_FORMS[i].2));
        i += 1;
    }
    out
}

fn push_unique(out: &mut Vec<(String, &'static str)>, lemma: String, reason: &'static str) {
    if !lemma.is_empty() && !out.iter().any(|(l, _)| l == &lemma) {
        out.push((lemma, reason));
    }
}

fn has_doubled_trailing_consonant(stem: &str) -> Option<&str> {
    let bytes = stem.as_bytes();
    if bytes.len() < 3 {
        return None;
    }
    let last = bytes[bytes.len() - 1];
    let prev = bytes[bytes.len() - 2];
    if last == prev && last.is_ascii_alphabetic() && !b"aeiouy".contains(&last) {
        std::str::from_utf8(&bytes[..bytes.len() - 1]).ok()
    } else {
        None
    }
}

pub fn deinflect_word(word_norm: &str) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    if word_norm.is_empty() {
        return out;
    }

    // 1. Possessives / contractions.
    let base = if let Some(s) = word_norm.strip_suffix("'s") {
        push_unique(&mut out, s.to_owned(), "possessive");
        s
    } else {
        word_norm
    };

    // 2. Irregular forms lookup (fast binary search).
    for (lemma, reason) in lookup_irregular(base) {
        push_unique(&mut out, lemma.to_owned(), reason);
    }

    // 3. Regular plural / 3rd-person singular rules.
    if let Some(stem) = base.strip_suffix("ies")
        && !stem.is_empty()
    {
        push_unique(&mut out, format!("{stem}y"), "plural/-ies");
    }
    if let Some(stem) = base.strip_suffix("ves")
        && !stem.is_empty()
    {
        push_unique(&mut out, format!("{stem}f"), "plural/-ves");
        push_unique(&mut out, format!("{stem}fe"), "plural/-ves");
    }
    if let Some(stem) = base.strip_suffix("es")
        && stem.len() >= 2
    {
        push_unique(&mut out, stem.to_owned(), "plural/-es");
    }
    if let Some(stem) = base.strip_suffix('s')
        && stem.len() >= 2
        && !base.ends_with("ss")
    {
        push_unique(&mut out, stem.to_owned(), "plural/-s");
    }

    // 4. Past / participle rules (-ied, -ed, -d, doubled consonant, silent-e).
    if let Some(stem) = base.strip_suffix("ied")
        && !stem.is_empty()
    {
        push_unique(&mut out, format!("{stem}y"), "past/-ied");
    }
    if let Some(stem) = base.strip_suffix("ed")
        && stem.len() >= 2
    {
        push_unique(&mut out, stem.to_owned(), "past/-ed");
        if let Some(undoubled) = has_doubled_trailing_consonant(stem) {
            push_unique(&mut out, undoubled.to_owned(), "past/-ed");
        }
        push_unique(&mut out, format!("{stem}e"), "past/-ed");
    } else if let Some(stem) = base.strip_suffix('d')
        && stem.len() >= 2
    {
        push_unique(&mut out, stem.to_owned(), "past/-d");
    }

    // 5. Gerund / present participle (-ying, -ing, doubled consonant, silent-e).
    if let Some(stem) = base.strip_suffix("ying")
        && !stem.is_empty()
    {
        push_unique(&mut out, format!("{stem}ie"), "gerund/-ying");
    }
    if let Some(stem) = base.strip_suffix("ing")
        && stem.len() >= 2
    {
        push_unique(&mut out, stem.to_owned(), "gerund/-ing");
        if let Some(undoubled) = has_doubled_trailing_consonant(stem) {
            push_unique(&mut out, undoubled.to_owned(), "gerund/-ing");
        }
        push_unique(&mut out, format!("{stem}e"), "gerund/-ing");
    }

    // 6. Comparatives & superlatives (-ier, -iest, -er, -est).
    if let Some(stem) = base.strip_suffix("ier")
        && !stem.is_empty()
    {
        push_unique(&mut out, format!("{stem}y"), "comparative/-ier");
    }
    if let Some(stem) = base.strip_suffix("iest")
        && !stem.is_empty()
    {
        push_unique(&mut out, format!("{stem}y"), "superlative/-iest");
    }
    if let Some(stem) = base.strip_suffix("er")
        && stem.len() >= 2
    {
        push_unique(&mut out, stem.to_owned(), "comparative/-er");
        if let Some(undoubled) = has_doubled_trailing_consonant(stem) {
            push_unique(&mut out, undoubled.to_owned(), "comparative/-er");
        }
        push_unique(&mut out, format!("{stem}e"), "comparative/-er");
    }
    if let Some(stem) = base.strip_suffix("est")
        && stem.len() >= 2
    {
        push_unique(&mut out, stem.to_owned(), "superlative/-est");
        if let Some(undoubled) = has_doubled_trailing_consonant(stem) {
            push_unique(&mut out, undoubled.to_owned(), "superlative/-est");
        }
        push_unique(&mut out, format!("{stem}e"), "superlative/-est");
    }

    // 7. Adverbs (-ily, -ly).
    if let Some(stem) = base.strip_suffix("ily")
        && !stem.is_empty()
    {
        push_unique(&mut out, format!("{stem}y"), "adverb/-ily");
    }
    if let Some(stem) = base.strip_suffix("ly")
        && stem.len() >= 2
    {
        push_unique(&mut out, stem.to_owned(), "adverb/-ly");
    }

    out
}
