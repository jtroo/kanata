use super::*;

#[test]
fn roll_alone_acts_like_a_normal_key() {
    let result = simulate(
        "(defsrc a b)
         (deflayer base (roll t lctl) b)",
        "d:a t:10 u:a t:10 d:b t:10 u:b t:10",
    )
    .to_ascii();
    assert_eq!("dn:LCtrl t:10ms up:LCtrl t:10ms dn:B t:10ms up:B", result);
}

#[test]
fn roll_kept_while_same_tag_held() {
    let result = simulate(
        "(defsrc a s c)
         (deflayer base (roll t lctl) (roll t lmet) c)",
        "d:a t:10 d:s t:10 u:a t:10 d:c t:10 u:c t:10 u:s t:10",
    )
    .to_ascii();
    assert_eq!(
        "dn:LCtrl t:10ms dn:LGui t:20ms dn:C t:10ms up:C t:10ms up:LCtrl up:LGui",
        result
    );
}

#[test]
fn roll_chain_releases_with_last_key_of_tag() {
    // a -> s -> release a -> d -> release s -> release d.
    // lctl and lmet stay until d, the last held key of the tag, is released.
    let result = simulate(
        "(defsrc a s d c)
         (deflayer base (roll t lctl) (roll t lmet) (roll t lalt) c)",
        "d:a t:10 d:s t:10 u:a t:10 d:d t:10 u:s t:10 d:c t:10 u:c t:10 u:d t:10",
    )
    .to_ascii();
    assert_eq!(
        "dn:LCtrl t:10ms dn:LGui t:20ms dn:LAlt t:20ms dn:C t:10ms up:C t:10ms \
         up:LCtrl up:LGui up:LAlt",
        result
    );
}

#[test]
fn roll_other_tag_does_not_anchor() {
    // a and d have different tags, so holding d does not keep lctl.
    let result = simulate(
        "(defsrc a d c)
         (deflayer base (roll t1 lctl) (roll t2 lalt) c)",
        "d:a t:10 d:d t:10 u:a t:10 d:c t:10 u:c t:10 u:d t:10",
    )
    .to_ascii();
    assert_eq!(
        "dn:LCtrl t:10ms dn:LAlt t:10ms up:LCtrl t:10ms dn:C t:10ms up:C t:10ms up:LAlt",
        result
    );
}

const TWO_TAGS_CFG: &str = "
(defsrc a b c d e f)
(deflayer base
  (roll t1 lctl) (roll t1 lsft) c
  (roll t2 lalt) (roll t2 lmet) f)
";

#[test]
fn roll_two_tags_interleaved() {
    // relative time:
    // t1 | a -> b                         -> release a -> c -> release b
    // t2 |         d -> e -> release d -> f                               -> release e
    let result = simulate(
        TWO_TAGS_CFG,
        "d:a t:10 d:b t:10 d:d t:10 d:e t:10 u:d t:10 d:f t:10 u:f t:10 \
         u:a t:10 d:c t:10 u:c t:10 u:b t:10 d:c t:10 u:c t:10 u:e t:10",
    )
    .to_ascii();
    assert_eq!(
        "dn:LCtrl t:10ms dn:LShift t:10ms dn:LAlt t:10ms dn:LGui t:20ms \
         dn:F t:10ms up:F t:20ms dn:C t:10ms up:C t:10ms up:LCtrl up:LShift t:10ms \
         dn:C t:10ms up:C t:10ms up:LAlt up:LGui",
        result
    );
}

#[test]
fn roll_two_tags_interleaved_other_tag_ends_first() {
    // Same as above, but tag t2 ends while t1 is still rolling.
    let result = simulate(
        TWO_TAGS_CFG,
        "d:a t:10 d:b t:10 d:d t:10 d:e t:10 u:d t:10 d:f t:10 u:f t:10 \
         u:a t:10 u:e t:10 d:c t:10 u:c t:10 u:b t:10",
    )
    .to_ascii();
    assert_eq!(
        "dn:LCtrl t:10ms dn:LShift t:10ms dn:LAlt t:10ms dn:LGui t:20ms \
         dn:F t:10ms up:F t:20ms up:LAlt up:LGui t:10ms dn:C t:10ms up:C t:10ms \
         up:LCtrl up:LShift",
        result
    );
}

#[test]
fn roll_xx_anchor() {
    let result = simulate(
        "(defsrc a g c)
         (deflayer base (roll t lctl) (roll t XX) c)",
        "d:a t:10 d:g t:10 u:a t:10 d:c t:10 u:c t:10 u:g t:10 d:c t:10 u:c t:10",
    )
    .to_ascii();
    assert_eq!(
        "dn:LCtrl t:30ms dn:C t:10ms up:C t:10ms up:LCtrl t:10ms dn:C t:10ms up:C",
        result
    );
}

#[test]
fn roll_layer_while_held() {
    let result = simulate(
        "(defsrc a g c)
         (deflayer base (roll t (layer-while-held l2)) (roll t XX) c)
         (deflayer l2 _ _ x)",
        "d:a t:10 d:g t:10 u:a t:10 d:c t:10 u:c t:10 u:g t:10 d:c t:10 u:c t:10",
    )
    .to_ascii();
    assert_eq!("t:30ms dn:X t:10ms up:X t:20ms dn:C t:10ms up:C", result);
}

#[test]
fn roll_multi_and_output_chord() {
    // Both forms stay active while the anchor is held,
    // including across the press of another key.
    let result = simulate(
        "(defsrc a s g c)
         (deflayer base (roll t (multi lctl lalt)) (roll t M-lsft) (roll t XX) c)",
        "d:a t:10 d:s t:10 d:g t:10 u:a t:10 u:s t:10 d:c t:10 u:c t:10 u:g t:10",
    )
    .to_ascii();
    assert_eq!(
        "dn:LCtrl dn:LAlt t:10ms dn:LGui dn:LShift t:40ms dn:C t:10ms up:C t:10ms \
         up:LCtrl up:LAlt up:LGui up:LShift",
        result
    );
}

#[test]
fn roll_in_tap_hold_release() {
    // The motivating case from the issue:
    // hold d for ctrl, hold g as an anchor, release d,
    // then tap d again to get ctrl+d.
    let result = simulate(
        "(defsrc d g c)
         (deflayer base
           (tap-hold-release 200 200 d (roll t lctl))
           (tap-hold-release 200 200 g (roll t XX))
           c)",
        "d:d t:250 d:g t:250 u:d t:10 d:d t:10 u:d t:10 d:c t:10 u:c t:10 u:g t:10",
    )
    .to_ascii();
    assert_eq!(
        "t:200ms dn:LCtrl t:320ms dn:D t:6ms up:D t:4ms dn:C t:10ms up:C t:10ms up:LCtrl",
        result
    );
}

#[test]
fn roll_repress_rolled_key() {
    // a rolls lctl, then a is pressed and released again while g is still held.
    // lctl stays until g is released.
    let result = simulate(
        "(defsrc a g c)
         (deflayer base (roll t lctl) (roll t XX) c)",
        "d:a t:10 d:g t:10 u:a t:10 d:a t:10 u:a t:10 d:c t:10 u:c t:10 u:g t:10",
    )
    .to_ascii();
    assert_eq!("dn:LCtrl t:50ms dn:C t:10ms up:C t:10ms up:LCtrl", result);
}

#[test]
fn roll_in_multi_keeps_only_roll_keys() {
    // The `a` outside of roll is released normally, lctl is kept.
    let result = simulate(
        "(defsrc a g c)
         (deflayer base (multi a (roll t lctl)) (roll t XX) c)",
        "d:a t:10 d:g t:10 u:a t:10 d:c t:10 u:c t:10 u:g t:10",
    )
    .to_ascii();
    assert_eq!(
        "dn:A dn:LCtrl t:20ms up:A t:10ms dn:C t:10ms up:C t:10ms up:LCtrl",
        result
    );
}

const REVERSE_RELEASE_CFG: &str = "
(defsrc a b c)
(deflayer base
  (multi (roll t1 lctl) reverse-release-order)
  (multi (roll t1 lsft) reverse-release-order)
  c)
";

#[test]
fn roll_reverse_release_order() {
    // Releasing a outputs nothing because lctl is kept.
    // Releasing b ends the group: the last pressed key is released first.
    let result = simulate(
        REVERSE_RELEASE_CFG,
        "d:a t:10 d:b t:10 u:a t:10 d:c t:10 u:c t:10 u:b t:10",
    )
    .to_ascii();
    assert_eq!(
        "dn:LCtrl t:10ms dn:LShift t:20ms dn:C t:10ms up:C t:10ms up:LShift up:LCtrl",
        result
    );
}

#[test]
fn roll_reverse_release_order_last_pressed_released_first() {
    // The order follows the key presses, not which key ends the group.
    let result = simulate(
        REVERSE_RELEASE_CFG,
        "d:a t:10 d:b t:10 u:b t:10 d:c t:10 u:c t:10 u:a t:10",
    )
    .to_ascii();
    assert_eq!(
        "dn:LCtrl t:10ms dn:LShift t:20ms dn:C t:10ms up:C t:10ms up:LShift up:LCtrl",
        result
    );
}

#[test]
fn roll_one_key_in_two_tags() {
    // a is in both groups. Each group keeps and ends only its own keys.
    let result = simulate(
        "(defsrc a b c d)
         (deflayer base
           (multi (roll t1 lctl) (roll t2 lalt)) (roll t1 XX) (roll t2 XX) d)",
        "d:a t:10 d:b t:10 d:c t:10 u:a t:10 u:b t:10 d:d t:10 u:d t:10 u:c t:10 \
         d:d t:10 u:d t:10",
    )
    .to_ascii();
    assert_eq!(
        "dn:LCtrl dn:LAlt t:40ms up:LCtrl t:10ms dn:D t:10ms up:D t:10ms up:LAlt t:10ms \
         dn:D t:10ms up:D",
        result
    );
}

#[test]
fn roll_one_key_twice_in_same_tag() {
    let result = simulate(
        "(defsrc a b)
         (deflayer base (multi (roll t lctl) (roll t lalt)) (roll t lsft))",
        "d:a t:10 d:b t:10 u:a t:10 u:b t:10 d:b t:10 u:b t:10",
    )
    .to_ascii();
    assert_eq!(
        "dn:LCtrl dn:LAlt t:10ms dn:LShift t:20ms up:LCtrl up:LAlt up:LShift t:10ms \
         dn:LShift t:10ms up:LShift",
        result
    );
}
