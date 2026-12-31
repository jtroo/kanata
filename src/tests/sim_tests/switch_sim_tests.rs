use super::*;

#[test]
fn sim_switch_layer() {
    let result = simulate(
        "
         (defcfg)
         (defsrc a b)
         (defalias b (switch
            ((layer base)) x break
            ((layer other)) y break))
         (deflayer base (layer-while-held other) @b)
         (deflayer other XX @b)
        ",
        "d:b u:b t:10 d:a d:b u:b u:a t:10",
    )
    .no_time();
    assert_eq!("out:↓X out:↑X out:↓Y out:↑Y", result);
}

#[test]
fn sim_switch_base_layer() {
    let result = simulate(
        "
         (defcfg)
         (defsrc a b c)
         (defalias b (switch
            ((base-layer base)) x break
            ((base-layer other)) y break))
         (deflayer base (layer-switch other) @b c)
         (deflayer other XX @b (layer-while-held base))
        ",
        "d:b u:b t:10 d:a d:b u:b u:a t:10 d:c t:10 d:b t:10 u:c u:b t:10",
    )
    .no_time();
    assert_eq!("out:↓X out:↑X out:↓Y out:↑Y out:↓Y out:↑Y", result);
}

#[test]
fn sim_switch_noop() {
    let result = simulate(
        "
         (defsrc)
         (deflayermap (-) a XX b (switch
          ((input real a)) c break
          () d break
         ))
        ",
        "d:a d:b t:10 u:a u:b t:10 d:b u:b t:10",
    )
    .no_time();
    assert_eq!("out:↓C out:↑C out:↓D out:↑D", result);
}

#[test]
fn sim_switch_trans_not_top_layer() {
    let result = simulate(
        "
        (defalias init (multi (layer-while-held l1) (layer-while-held l2) (layer-while-held l3) (layer-while-held l4)))
        (defsrc a b)
        (deflayer l0 c @init)
        (deflayer l1 b @init)
        (deflayer l2 (switch () _ break) @init)
        (deflayer l3 _ @init)
        (deflayer l4 _ @init)
        ",
        "d:b t:20 d:a t:10 u:a t:100 d:a t:10 u:a t:100",
    )
    .to_ascii();
    assert_eq!("t:20ms dn:B t:10ms up:B t:100ms dn:B t:10ms up:B", result);
}

#[test]
fn sim_switch_not_logic() {
    let result = simulate(
        "
        (defsrc a)
        (deflayer base
          (switch
            ((or (not (or b)) b)) x break
            () y break))
        ",
        "d:a t:10 u:a t:10",
    )
    .to_ascii();
    assert_eq!("dn:X t:10ms up:X", result);
    let result = simulate(
        "
        (defsrc a)
        (deflayer base
          (switch
            ((or (not b) b)) x break
            () y break))
        ",
        "d:a t:10 u:a t:10",
    )
    .to_ascii();
    assert_eq!("dn:X t:10ms up:X", result);
}

/// The configuration guide recommends naming device IDs with `defvar`, so `definputdevices` has
/// to resolve variables the same way `device-history` does.
#[test]
fn definputdevices_accepts_variables() {
    let result = simulate(
        r#"(defvar
             id-internal 1
             kbd-name "Apple Internal Keyboard"
           )
           (definputdevices
             $id-internal ((name $kbd-name))
           )
           (defsrc a)
           (deflayer base
             (switch ((device-history $id-internal 1)) x break () a break))"#,
        "d:a t:10 u:a t:10",
    )
    .to_ascii();
    assert_eq!("dn:A t:10ms up:A", result);
}

#[test]
fn switch_input_does_not_match_released_oneshot() {
    let result = simulate(
        "
        (defsrc a b c)
        (deflayer l
          (one-shot 200 nop0)
          (switch
            ((input real a)) b break
            ((input real c)) d break
            () c break
          )
          (one-shot 200 (layer-while-held l2))
        )
        (deflayermap l2)
        ",
        "d:a t:50 u:a t:50 d:b t:50 u:b t:50 \n\
         d:c t:50 u:c t:50 d:b t:50 u:b t:50",
    )
    .to_ascii();
    assert_eq!("t:100ms dn:C t:50ms up:C t:150ms dn:C t:50ms up:C", result);
}

#[test]
fn switch_input_history_ignores_queued_press() {
    // Regression test for #1946.
    // `b` is pressed before the switch is processed, but it did not activate the switch.
    let result = simulate(
        "
        (defsrc a b)
        (deflayer base
          (switch
            ((input-history real a 1)) 1 fallthrough
            ((input-history real a 2)) 2 fallthrough
            ((input-history real a 3)) 3 fallthrough)
          b)
        ",
        "d:a d:b t:10 u:a u:b t:10",
    )
    .to_ascii();
    assert_eq!("dn:Kb1 t:1ms dn:B t:9ms up:Kb1 t:1ms up:B", result);
}

#[test]
fn switch_input_history_ignores_presses_queued_by_tap_hold() {
    // The tap-hold on `f` delays all key presses until `f` is released.
    // For the switch on `s`, recency 1 is `s`, 2 is `f` and 3 is the first press of `b`,
    // regardless of `b` being pressed again before the switch is processed.
    let cfg = "
        (defsrc f s b)
        (deflayer base
          (tap-hold 200 200 f lctl)
          (switch
            ((and (input-history real s 1)
                  (input-history real f 2)
                  (input-history real b 3))) x break
            () y break)
          b)
        ";
    let first_b = "d:b t:10 u:b t:10";
    let result = simulate(
        cfg,
        &format!("{first_b} d:f t:10 d:s t:10 u:f t:20 u:s t:20"),
    )
    .to_ascii();
    assert_eq!(
        "dn:B t:10ms up:B t:30ms dn:F t:6ms dn:X t:1ms up:F t:13ms up:X",
        result
    );
    let result = simulate(
        cfg,
        &format!("{first_b} d:f t:10 d:s t:10 d:b t:10 u:f t:20 u:s t:10 u:b t:20"),
    )
    .to_ascii();
    assert_eq!(
        "dn:B t:10ms up:B t:40ms dn:F t:6ms dn:X t:1ms dn:B t:1ms up:F t:12ms up:X t:10ms up:B",
        result
    );
}

#[test]
fn switch_input_history_ignores_press_queued_by_chords_v2() {
    // `f` times out and lets the switch on `s` be processed
    // while `b` is still waiting for `c` to potentially activate the chord.
    let result = simulate(
        "
        (defcfg concurrent-tap-hold yes)
        (defsrc f s b c)
        (deflayer base
          (tap-hold 200 200 f lctl)
          (switch
            ((input-history real s 1)) x break
            () y break)
          b c)
        (defchordsv2 (b c) d 50 all-released ())
        ",
        "d:f t:100 d:s t:90 d:b t:100 u:f u:s u:b t:10",
    )
    .to_ascii();
    assert_eq!(
        "t:198ms dn:LCtrl t:1ms dn:X t:42ms dn:B t:49ms up:LCtrl t:1ms up:X t:1ms up:B",
        result
    );
}
