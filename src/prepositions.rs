use regex::{Regex, RegexBuilder};
use std::sync::LazyLock;

/// Title-casing exceptions, with multiword phrases before single-word alternatives so phrase
/// matches take precedence over their first word.
///
/// A match requires tokenizer whitespace or end-of-input; `or:` is a special case accepted only before tokenizer whitespace.
/// Delimiters are excluded from the preposition capture.
/// ASCII case is ignored except for one-letter alternatives, which are lowercase-only so uppercase
/// initials are not classified as prepositions. The accented character in `vis-à-vis` remains exact.
pub(crate) static PREPOSITIONS: LazyLock<Regex> = LazyLock::new(|| {
  let ws = r"(?u:[\x20\t\n\u{00a0}]+)";
  let pattern = r"(?x)
  ^(?:
    (?P<or_colon>(?i:or)):[\x20\t\n\u{00a0}]
  | (?P<preposition>(?i-u:
      as{ws}long{ws}as
    | as{ws}soon{ws}as
    | regardless{ws}of
    | subsequent{ws}to
    | according{ws}to
    | pursuant{ws}to
    | rather{ws}than
    | apart{ws}from
    | as{ws}regards
    | aside{ws}from
    | because{ws}of
    | except{ws}for
    | instead{ws}of
    | outside{ws}of
    | inside{ws}of
    | ahead{ws}of
    | close{ws}to
    | far{ws}from
    | out{ws}from
    | owing{ws}to
    | prior{ws}to
    | right{ws}of
    | where{ws}as
    | back{ws}to
    | near{ws}to
    | next{ws}to
    | such{ws}as
    | that{ws}of
    | as{ws}for
    | as{ws}per
    | due{ws}to
    | out{ws}of
    | as{ws}if
    | as{ws}of
    | on{ws}to
    | up{ws}to
    | vis\-(?u-i:à)\-vis
    | notwithstanding | throughout | underneath | alongside | forenenst
    | although | against | amongst | apropos | astride | athwart | barring
    | because | beneath | besides | between | despite | through | thruout
    | towards | without | across | amidst | anenst | around | before
    | behind | beside | beyond | during | except | inside | modulo
    | toward | unless | versus | within | about | above | afore | after
    | along | among | aside | below | circa | given | since | under
    | until | while | amid | apud | atop | down | from | into | lest
    | like | near | next | onto | over | plus | sans | than | thru
    | till | unto | upon | when | with | and | but | for | nor | off
    | out | per | pro | qua | the | van | via | von | yet | al | an
    | as | at | by | ca | d' | de | et | if | in | of | on | or | so
    | to | up | vs | (?-i:[a-hj-uw-z])
  ))([\x20\t\n\u{00a0}]|$)
  )
".replace("{ws}", ws);
  RegexBuilder::new(&pattern)
    .case_insensitive(true)
    .build()
    .unwrap()
});
