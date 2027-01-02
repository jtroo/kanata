use super::*;

static SIMPLE_NONOVERLAPPING_CHORD_CFG: &str = "\
(defcfg process-unmapped-keys yes concurrent-tap-hold yes) \
(defsrc) \
(defalias c c)
(defvar d d)
(deflayer base) \
(defchordsv2 \
  (a b) @c 200 all-released () \
  (b z) $d 200 first-release () \
)";

#[test]
fn sim_chord_basic_repeated_last_release() {
    let result = simulate(
        SIMPLE_NONOVERLAPPING_CHORD_CFG,
        "d:a t:50 d:b t:50 u:a t:50 u:b t:50 \
         d:b t:50 d:a t:50 u:b t:50 u:a t:50 ",
    );
    assert_eq!(
        "t:50ms\nout:↓C\nt:102ms\nout:↑C\nt:98ms\nout:↓C\nt:102ms\nout:↑C",
        result
    );
}

#[test]
fn sim_chord_min_idle_takes_effect() {
    let result = simulate(
        SIMPLE_NONOVERLAPPING_CHORD_CFG,
        "d:z t:20 d:a t:20 d:b t:20 d:d t:20",
    );
    assert_eq!(
        "t:21ms
out:↓Z
t:1ms
out:↓A
t:39ms
out:↓B
t:1ms
out:↓D",
        result
    );
}

#[test]
fn sim_timeout_hold_key() {
    let result = simulate(SIMPLE_NONOVERLAPPING_CHORD_CFG, "d:z t:201 d:b t:200");
    assert_eq!(
        "t:201ms
out:↓Z
t:1ms
out:↓B",
        result
    );
}

#[test]
fn sim_chord_basic_repeated_first_release() {
    let result = simulate(
        SIMPLE_NONOVERLAPPING_CHORD_CFG,
        "d:z t:50 d:b t:50 u:z t:50 u:b t:50 \
        d:z t:50 d:b t:50 u:z t:50 u:b t:50 ",
    );
    assert_eq!(
        "t:50ms\nout:↓D\nt:52ms\nout:↑D\nt:148ms\nout:↓D\nt:52ms\nout:↑D",
        result
    );
}

static SIMPLE_OVERLAPPING_CHORD_CFG: &str = "\
(defcfg process-unmapped-keys yes concurrent-tap-hold yes
 chords-v2-min-idle-experimental 5)
(defsrc)
(deflayer base)
(defchordsv2-experimental
  (a b) c 200 all-released ()
  (a b z) d 250 first-release ()
  (a b z y) e 400 first-release ()
)";

#[test]
fn sim_chord_overlapping_timeout() {
    let result = simulate(SIMPLE_OVERLAPPING_CHORD_CFG, "d:a d:b t:201 d:z t:500").to_ascii();
    assert_eq!("t:400ms dn:D", result);
}

#[test]
fn sim_chord_overlapping_timeout_v2() {
    let result = simulate(
        "
(defcfg process-unmapped-keys yes
 concurrent-tap-hold yes)
(defsrc e f j)
(deflayermap (layer1))
(defchordsv2
 (e f) lctl 5 all-released ()
 (f j) ret  10 first-release ()
)
        ",
        "d:f t:7 d:j t:100",
    )
    .to_ascii();
    assert_eq!("t:7ms dn:Enter", result);
}

#[test]
fn sim_chord_pending_can_still_evaluate_to_individual() {
    let result = simulate(
        "
(defcfg process-unmapped-keys yes
 concurrent-tap-hold yes)
(defsrc e f j)
(deflayermap (layer1))
(defchordsv2
 (e f) lctl 5 all-released ()
 (e f j) lsft 10 all-released ()
)
        ",
        "d:e t:7 d:f t:15",
    )
    .to_ascii();
    assert_eq!("t:11ms dn:E t:1ms dn:F", result);
}

#[test]
fn sim_chord_overlapping_release() {
    let result = simulate(
        SIMPLE_OVERLAPPING_CHORD_CFG,
        "d:a d:b t:100 u:a d:z t:300 u:b t:300",
    )
    .to_ascii();
    assert_eq!("t:100ms dn:C t:401ms dn:Z t:3ms up:C", result);
}

#[test]
fn sim_presses_for_old_chord_repress_into_new_chord() {
    let result = simulate(
        SIMPLE_OVERLAPPING_CHORD_CFG,
        "d:a d:b t:50 u:a t:50 d:z t:50 u:b t:50 d:a d:b t:50 u:a t:50",
    )
    .to_ascii();
    assert_eq!("t:50ms dn:C t:200ms dn:D t:11ms up:C t:1ms up:D", result);
}

#[test]
fn sim_chord_activate_largest_overlapping() {
    let result = simulate(
        SIMPLE_OVERLAPPING_CHORD_CFG,
        "d:a t:50 d:b t:50 d:z t:50 d:y t:50 u:b t:50",
    );
    assert_eq!("t:150ms\nout:↓E\nt:52ms\nout:↑E", result);
}

static SIMPLE_DISABLED_LAYER_CHORD_CFG: &str = "\
(defcfg process-unmapped-keys yes concurrent-tap-hold yes)
(defsrc)
(deflayermap (1) 2 (layer-switch 2)
                 3 (layer-switch 3))
(deflayermap (2) 3 (layer-while-held 3)
                 1 (layer-while-held 1))
(deflayermap (3) 2 (layer-while-held 2)
                 1 (layer-while-held 1))
(defchordsv2
  (a b) x 200 all-released (1)
  (c d) y 200 all-released (2)
  (e f) z 200 all-released (3)
)";

#[test]
fn sim_chord_layer_1_switch_disabled() {
    let result = simulate(
        SIMPLE_DISABLED_LAYER_CHORD_CFG,
        "d:a t:50 d:b t:50 d:c t:50 d:d t:50 d:e t:50 d:f t:50",
    );
    assert_eq!(
        "t:1ms\nout:↓A\nt:50ms\nout:↓B\nt:99ms\nout:↓Y\nt:100ms\nout:↓Z",
        result
    );
}

#[test]
fn sim_chord_layer_2_switch_disabled() {
    let result = simulate(
        SIMPLE_DISABLED_LAYER_CHORD_CFG,
        "d:2 t:50 d:a t:50 d:b t:50 d:c t:50 d:d t:50 d:e t:50 d:f t:50",
    );
    assert_eq!(
        "t:100ms\nout:↓X\nt:51ms\nout:↓C\nt:50ms\nout:↓D\nt:99ms\nout:↓Z",
        result
    );
}

#[test]
fn sim_chord_layer_3_switch_disabled() {
    let result = simulate(
        SIMPLE_DISABLED_LAYER_CHORD_CFG,
        "d:3 t:50 d:a t:50 d:b t:50 d:c t:50 d:d t:50 d:e t:50 d:f t:50",
    );
    assert_eq!(
        "t:100ms\nout:↓X\nt:100ms\nout:↓Y\nt:51ms\nout:↓E\nt:50ms\nout:↓F",
        result
    );
}

#[test]
fn sim_chord_layer_1_held_disabled() {
    let result = simulate(
        SIMPLE_DISABLED_LAYER_CHORD_CFG,
        "d:3 t:50 d:1 t:50 d:a t:50 d:b t:50 d:c t:50 d:d t:50 d:e t:50 d:f t:50",
    );
    assert_eq!(
        "t:101ms\nout:↓A\nt:50ms\nout:↓B\nt:99ms\nout:↓Y\nt:100ms\nout:↓Z",
        result
    );
}

#[test]
fn sim_chord_layer_2_held_disabled() {
    let result = simulate(
        SIMPLE_DISABLED_LAYER_CHORD_CFG,
        "d:3 t:50 d:2 t:50 d:a t:50 d:b t:50 d:c t:50 d:d t:50 d:e t:50 d:f t:50",
    );
    assert_eq!(
        "t:150ms\nout:↓X\nt:51ms\nout:↓C\nt:50ms\nout:↓D\nt:99ms\nout:↓Z",
        result
    );
}

#[test]
fn sim_chord_layer_3_held_disabled() {
    let result = simulate(
        SIMPLE_DISABLED_LAYER_CHORD_CFG,
        "d:2 t:50 d:3 t:50 d:a t:50 d:b t:50 d:c t:50 d:d t:50 d:e t:50 d:f t:50",
    );
    assert_eq!(
        "t:150ms\nout:↓X\nt:100ms\nout:↓Y\nt:51ms\nout:↓E\nt:50ms\nout:↓F",
        result
    );
}

#[test]
fn sim_chord_layer_3_repeat() {
    let result = simulate(
        SIMPLE_DISABLED_LAYER_CHORD_CFG,
        "d:3 t:50 d:a t:50 d:b t:50 r:b t:50 r:b t:50\n\
         d:d t:50 d:c t:50 r:c t:50 r:d t:50",
    );
    assert_eq!(
        "t:100ms\nout:↓X\nt:50ms\nout:↓X\nt:50ms\nout:↓X\n\
         t:100ms\nout:↓Y\nt:50ms\nout:↓Y\nt:50ms\nout:↓Y",
        result
    );
}

static CHORD_INTO_TAP_HOLD_CFG: &str = "\
(defcfg process-unmapped-keys yes concurrent-tap-hold yes)
(defsrc)
(deflayer base)
(defchordsv2
  (a b) (tap-hold 200 200 x y) 200 all-released ()
)";

#[test]
fn sim_chord_into_tap_hold() {
    let result = simulate(
        CHORD_INTO_TAP_HOLD_CFG,
        "d:a t:50 d:b t:150 u:a u:b t:5 \
         d:a t:50 d:b t:149 u:a u:b t:1000",
    );
    assert_eq!(
        "t:199ms\nout:↓Y\nt:10ms\nout:↑Y\nt:195ms\nout:↓X\nt:10ms\nout:↑X",
        result
    );
}

static CHORD_WITH_PENDING_UNDERLYING_TAP_HOLD: &str = "\
(defcfg process-unmapped-keys yes concurrent-tap-hold yes)
(defsrc)
(deflayermap (base) a (tap-hold 200 200 a b))
(defchordsv2
  (b c) d 100 all-released ()
)";

#[test]
fn sim_chord_pending_tap_hold() {
    let result = simulate(
        CHORD_WITH_PENDING_UNDERLYING_TAP_HOLD,
        "d:a t:10 d:b t:10 d:c t:300",
    );
    // unlike other actions, chordv2 activations
    // are intentionally not delayed by waiting actions like tap-hold.
    assert_eq!("t:20ms\nout:↓D\nt:179ms\nout:↓B", result);
}

static CHORD_WITH_TRANSPARENCY: &str = "\
(defcfg process-unmapped-keys yes concurrent-tap-hold yes)
(defsrc)
(deflayer base)
(defchordsv2
  (a b) _ 100 all-released ()
)";

#[test]
#[should_panic]
fn sim_denies_transparent() {
    simulate(CHORD_WITH_TRANSPARENCY, "");
}

#[test]
fn sim_chord_eager_tapholdpress_activation() {
    let result = simulate(
        "
    (defcfg concurrent-tap-hold yes)
    (defsrc caps j k bspc)
    (deflayer one (tap-hold-press 0 200 esc lctl) j k bspc)
    (defvirtualkeys bspc bspc)
    (defchordsv2
      (j k) (multi
        (on-press press-vkey bspc)
        (on-release release-vkey bspc)
        (fork XX bspc (nop9))) 75 first-release ()
    )
        ",
        "d:caps t:10 d:j d:k t:100 r:bspc t:10 r:bspc t:10 u:j u:k t:100 u:caps t:1000",
    )
    .to_ascii();
    assert_eq!(
        "t:12ms dn:LCtrl t:7ms dn:BSpace t:91ms dn:BSpace t:10ms dn:BSpace t:15ms up:BSpace t:95ms up:LCtrl",
        result
    );
}

#[test]
fn sim_chord_eager_tapholdrelease_activation() {
    let result = simulate(
        "
(defcfg concurrent-tap-hold yes)
(defsrc)
(deflayermap (base)
  caps (tap-hold-release 0 200 esc lctl))

;; defines a vkey named v-$key, example v-bspc
;; and an alias @v-bspc that press and and releases the v-key
;; within on-press and on-release respectively.
(deftemplate v- (key)
  (defvirtualkeys (concat v- $key) $key)
  (defalias (concat v- $key)
    (multi (on-press press-vkey (concat v- $key)) (on-release release-vkey (concat v- $key))))
)

(t! v- bspc)
(t! v- del)
(defchordsv2
  (j k) @v-bspc 75 first-release ()
  (s d) @v-del 75 first-release ()
)
        ",
        "d:caps t:10 d:j d:k t:10 u:j u:k t:100 u:caps t:1000",
    )
    .to_ascii();
    assert_eq!(
        "t:20ms dn:LCtrl t:7ms dn:BSpace t:6ms up:BSpace t:87ms up:LCtrl",
        result
    );
}

#[test]
fn sim_chord_release_nonchord_key_has_correct_order() {
    let result = simulate(
        "
    (defcfg concurrent-tap-hold yes)
    (defsrc ralt j k)
    (deflayer base _ _ _)
    (defchordsv2
      (j k) l 75 first-release ()
    )
        ",
        "d:ralt t:1000 d:j t:1 u:ralt t:100 u:j t:100",
    )
    .to_ascii();
    assert_eq!(
        "t:1ms dn:RAlt t:1075ms dn:J t:1ms up:RAlt t:24ms up:J",
        result
    );
}

#[test]
fn sim_chord_simultaneous_macro() {
    let result = simulate(
        "
        (defsrc a b o)
        (deflayer default
          (chord base a)
          (chord base b)
          (chord base o)
        )
        (defchords base 500
          (a) (macro a z)
          (b) (macro b)
          (o) o
          (a o) o
        )
        ",
        "d:a t:10 d:b t:500",
    )
    .to_ascii();
    assert_eq!(
        "t:502ms dn:A dn:B t:1ms up:A up:B t:1ms dn:Z t:1ms up:Z",
        result
    );
}

#[test]
#[should_panic]
fn sim_chord_error_on_duplicate_keyset() {
    simulate(
        "
(defcfg concurrent-tap-hold yes)
(defsrc)
(deflayer base)
(defchordsv2
 (1 2) (one-shot 2000 lsft) 20 all-released ()
 (2 1) (one-shot 2000 lctl) 20 all-released ()
)
        ",
        "",
    );
}

#[test]
fn sim_chord_oneshot() {
    let result = simulate(
        "
(defcfg concurrent-tap-hold yes)
(defsrc)(deflayer base)
(defchordsv2
  (a b) (one-shot 2500 rsft) 35 first-release ()
)
        ",
        "d:a t:10 d:b t:10 u:a t:10 u:b t:3000 \
         d:a t:10 d:b t:10 u:a t:10 u:b t:500 d:c u:c t:3000",
    )
    .to_ascii();
    assert_eq!(
        "t:10ms dn:RShift t:2500ms up:RShift t:530ms \
         dn:RShift t:521ms dn:C t:5ms up:RShift up:C",
        result
    );
}

#[test]
fn sim_chord_timeout_events() {
    let result = simulate(
        "
(defcfg
 concurrent-tap-hold yes
 process-unmapped-keys yes
)
(defvirtualkeys
 v-macro-word-end (macro spc)
)
(defsrc a b c)
(defchordsv2-experimental
 (a b c) (macro x y z (on-press tap-vkey v-macro-word-end)) 200 all-released ()
 (a b) (macro x y (on-press tap-vkey v-macro-word-end)) 200 all-released ()
)
(deflayer base a b c)
        ",
        "d:a t:10 d:b t:3000 u:a u:b t:100",
    )
    .to_ascii();
    assert_eq!(
        "t:201ms dn:X t:1ms up:X t:1ms dn:Y t:1ms up:Y t:4ms dn:Space t:1ms up:Space",
        result
    );
}

#[test]
fn sim_chordsv2_quick_release() {
    let result = simulate(
        "
(defsrc)
(defcfg concurrent-tap-hold yes)
(deflayermap layer1)
(defchordsv2
 (k l) rsft 75 all-released ()
)
        ",
        "
d:k d:l t:10
d:t t:1
u:k t:1 u:l t:10
u:t t:10
",
    )
    .to_ascii();
    assert_eq!("dn:RShift t:11ms dn:T t:4ms up:RShift t:7ms up:T", result);
}

#[test]
fn sim_chordsv1_key_history_updates_once() {
    let result = simulate(
        "
(defsrc)
(defchords iobspc 50
  (i o) bspc
)
(deflayermap (base)
  i (chord iobspc i)
  o (chord iobspc o)
  t (switch
    ((key-history bspc 3)) a fallthrough
    ((key-history bspc 2)) b fallthrough
    ((key-history bspc 1)) c fallthrough
  )
)
        ",
        "
d:i d:o t:10
u:i u:o t:10
d:t u:t t:10
d:t u:t t:10
",
    )
    .to_ascii();
    // For first press of `t`, only position 1 should be filled.
    // The key history should unpause, so on pressing `t` again,
    // position 2 is now where bspc is because C was sent.
    assert_eq!(
        "t:1ms dn:BSpace t:10ms up:BSpace t:9ms dn:C t:1ms up:C t:9ms dn:B t:1ms up:B",
        result
    );
}

#[test]
fn sim_chordsv1_in_tap_hold_activates_on_hold_timeout() {
    let cfg = "
        (defsrc a b)
        (deflayer base
          (tap-hold 200 200 a (chord g x))
          (chord g y)
        )
        (defchords g 500
          (x) x
          (y) y
          (x y) z
        )
        ";
    let result = simulate(cfg, "d:a t:600 u:a t:100")
        .no_time()
        .no_releases()
        .to_ascii();
    assert_eq!("dn:X", result);
    let result = simulate(cfg, "d:a t:300 d:b t:300 u:a u:b t:100")
        .no_time()
        .no_releases()
        .to_ascii();
    assert_eq!("dn:Z", result);
}

#[test]
fn sim_chordsv1_in_tap_hold_timeout_action() {
    let result = simulate(
        "
        (defsrc a)
        (deflayer base (tap-hold-press-timeout 200 200 a b (chord g x)))
        (defchords g 500 (x) x)
        ",
        "d:a t:600 u:a t:100",
    )
    .no_time()
    .no_releases()
    .to_ascii();
    assert_eq!("dn:X", result);
}

#[test]
fn prior_idle_chord_participants() {
    // Tests a past bug where chordv2->tap-hold singles would not be evaluated correctly for
    // tap-hold require-prior-idle.
    let result = simulate(
        "
        (defcfg
          process-unmapped-keys yes
          concurrent-tap-hold yes
          tap-hold-require-prior-idle 150
        )
        (defsrc)
        (defchordsv2
          (j c) M-c 75 first-release ()
        )
        (deflayermap (main)
          j (tap-hold 200 300 j rmet)
          k (tap-hold 200 300 k rsft)
        )
        ",
        "d:j t:40 d:k t:320 d:spc t:40 u:spc t:40 u:k t:20 u:j t:200",
    )
    .to_ascii();
    assert_eq!(
        "t:298ms dn:RGui t:40ms dn:RShift t:23ms dn:Space \
         t:39ms up:Space t:40ms up:RShift t:20ms up:RGui",
        result
    );
}

static MIN_IDLE_OVERRIDE_CFG: &str = "
(defcfg
  process-unmapped-keys yes
  concurrent-tap-hold yes
  chords-v2-min-idle 200
)
(defsrc)
(deflayer base)
(defchordsv2
  (a s) 1 50 all-released ()
  (w c) 2 50 all-released () (min-idle 5)
  (e r) 3 50 all-released () (min-idle 300)
)";

#[test]
fn sim_chord_min_idle_override_activates_before_global_min_idle() {
    let result = simulate(
        MIN_IDLE_OVERRIDE_CFG,
        "d:x t:20 u:x t:40 d:w t:10 d:c t:50 u:w u:c t:50",
    )
    .to_ascii();
    assert_eq!("t:1ms dn:X t:19ms up:X t:50ms dn:Kb2 t:53ms up:Kb2", result);
}

#[test]
fn sim_chord_without_min_idle_override_uses_global_min_idle() {
    let result = simulate(
        MIN_IDLE_OVERRIDE_CFG,
        "d:x t:20 u:x t:40 d:a t:10 d:s t:50 u:a u:s t:200 d:a t:10 d:s t:50",
    )
    .to_ascii();
    assert_eq!(
        "t:1ms dn:X t:19ms up:X t:40ms dn:A t:10ms dn:S t:50ms up:A t:1ms up:S \
         t:209ms dn:Kb1",
        result
    );
}

#[test]
fn sim_chord_min_idle_override_can_be_longer_than_global() {
    let result = simulate(
        MIN_IDLE_OVERRIDE_CFG,
        "d:x t:20 u:x t:190 d:e t:10 d:r t:50",
    )
    .to_ascii();
    assert_eq!("t:1ms dn:X t:19ms up:X t:191ms dn:E t:9ms dn:R", result);
}

static CHORD_V1_KEYS_DIFFER_BY_LAYER_CFG: &str = "\
(defcfg process-unmapped-keys yes)
(defsrc a b c d)
(deflayer base
  (chord grp x) (chord grp y) (chord grp z) (layer-while-held other))
(deflayer other
  (chord grp y) (chord grp z) _ _)
(defchords grp 100
  (x) 1
  (y) 2
  (z) 3
  (x y) 4
  (y z) 5
)
";

#[test]
fn sim_chord_v1_uses_the_keys_of_its_own_layer() {
    let on_base = simulate(CHORD_V1_KEYS_DIFFER_BY_LAYER_CFG, "d:a t:10 d:b t:200").to_ascii();
    assert_eq!("t:10ms dn:Kb4", on_base);
    let on_other = simulate(
        CHORD_V1_KEYS_DIFFER_BY_LAYER_CFG,
        "d:d t:50 d:a t:10 d:b t:200",
    )
    .to_ascii();
    assert_eq!("t:60ms dn:Kb5", on_other);
}

#[test]
fn sim_chord_v1_single_key_uses_the_key_of_its_own_layer() {
    let result = simulate(
        CHORD_V1_KEYS_DIFFER_BY_LAYER_CFG,
        "d:d t:50 d:a t:10 u:a t:50",
    )
    .to_ascii();
    assert_eq!("t:60ms dn:Kb2 t:6ms up:Kb2", result);
}

#[test]
fn sim_chord_v1_combines_with_a_transparent_key() {
    // `c` is transparent on the `other` layer, so it is still `z` from the base layer.
    let result = simulate(
        CHORD_V1_KEYS_DIFFER_BY_LAYER_CFG,
        "d:d t:50 d:a t:10 d:c t:200",
    )
    .to_ascii();
    assert_eq!("t:60ms dn:Kb5", result);
}

#[test]
fn sim_chord_v1_layer_reusing_the_chord_keys_of_another_layer() {
    let result = simulate(
        "
        (defcfg process-unmapped-keys yes)
        (defsrc)
        (deflayermap (main)
          caps (tap-hold-press 0 180 caps (layer-while-held test)))
        (deflayermap (test)
          1 (chord cha n1)
          3 (chord cha n3)
          kp1 (chord cha kp1)
          kp3 (chord cha kp3)
          lctrl (layer-while-held test2))
        (deflayermap (test2)
          kp1 (chord cha n1)
          kp3 (chord cha n3))
        (defchords cha 65535
          (n1 n3) 2
          (kp1 kp3) 6)
        ",
        "d:caps d:lctl t:1000 d:kp1 d:kp3 t:1000",
    )
    .to_ascii();
    assert_eq!("t:1001ms dn:Kb2", result);
}
