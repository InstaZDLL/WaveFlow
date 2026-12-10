use super::*;

#[test]
fn token_subset_scores_like_query_match() {
    assert_eq!(
        str_score("Gloria Estefan - Get on Your Feet", "get on your feet"),
        100.0
    );
}

#[test]
fn accents_are_folded_before_words_are_compared() {
    assert_eq!(str_score("d\u{e9}j\u{e0} vu", "Deja Vu"), 100.0);
    // The same letters decomposed, as some taggers write them.
    assert_eq!(str_score("de\u{301}ja\u{300} vu", "DEJA VU"), 100.0);
    assert_eq!(str_score("Bj\u{f6}rk", "bjork"), 100.0);
}

#[test]
fn non_latin_words_are_compared_not_blanked() {
    // 夜曲 against itself, and against 稻香: two different songs.
    assert_eq!(str_score("\u{591c}\u{66f2}", "\u{591c}\u{66f2}"), 100.0);
    assert_eq!(str_score("\u{591c}\u{66f2}", "\u{7a3b}\u{9999}"), 0.0);
    // Кино against itself and against Звезда.
    assert_eq!(
        str_score(
            "\u{41a}\u{438}\u{43d}\u{43e}",
            "\u{43a}\u{438}\u{43d}\u{43e}"
        ),
        100.0
    );
    assert_eq!(
        str_score(
            "\u{41a}\u{438}\u{43d}\u{43e}",
            "\u{417}\u{432}\u{435}\u{437}\u{434}\u{430}"
        ),
        0.0
    );
    // Half-width katakana and full-width Latin read as their usual forms.
    assert_eq!(
        str_score(
            "\u{ff76}\u{ff8c}\u{ff9e}\u{ff84}\u{ff91}\u{ff7c}",
            "\u{30ab}\u{30d6}\u{30c8}\u{30e0}\u{30b7}"
        ),
        100.0
    );
    assert_eq!(str_score("\u{ff21}\u{ff22}\u{ff23}", "abc"), 100.0);
    // Greek: a word's final sigma (ς) is the σ an uppercase Σ lowers to.
    assert_eq!(
        str_score(
            "\u{39f}\u{394}\u{39f}\u{3a3}",
            "\u{3bf}\u{3b4}\u{3bf}\u{3c2}"
        ),
        100.0
    );
    // Two Greek titles that are not the same song stay apart.
    assert_eq!(
        str_score(
            "\u{3a3}\u{3b5} \u{3b8}\u{3c5}\u{3bc}\u{3ac}\u{3bc}\u{3b1}\u{3b9}",
            "\u{391}\u{3b3}\u{3ac}\u{3c0}\u{3b7} \u{3bc}\u{3bf}\u{3c5}"
        ),
        0.0
    );
    // A kana voicing mark stays with its word: が is not か.
    assert_eq!(str_score("\u{304c}", "\u{304b}"), 0.0);
}

#[test]
fn plaintext_drops_word_stamps() {
    let enhanced = "[00:01.00]<00:01.00>Hello <00:01.50>world";
    assert_eq!(synced_to_plaintext(enhanced), "Hello world");
}

#[test]
fn plaintext_keeps_non_timestamp_brackets() {
    let line = "[00:01.00]a < b and c > d";
    assert_eq!(synced_to_plaintext(line), "a < b and c > d");
}
