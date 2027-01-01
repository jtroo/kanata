use super::*;

#[test]
fn oneshot_pause() {
    let result = simulate(
        "
(defsrc a lmet rmet)
(deflayer base
  1 @lme @rme)
(deflayer numbers
  2 @lme @rme)
(deflayer navigation
  (one-shot 2000 lalt) @lme @rme)
(deflayer symbols
  4 @lme @rme)

(defvirtualkeys
  callum (switch
    ((and nop1 nop2)) (layer-while-held numbers) break
    (nop1) (layer-while-held navigation) break
    (nop2) (layer-while-held symbols) break)
  activate-callum (multi
   (one-shot-pause-processing 5)
   (switch
    ((or nop1 nop2))
     (multi (on-press release-vkey callum)
            (on-press press-vkey callum))
     break
    () (on-press release-vkey callum) break)))

(defalias
  lme (multi nop1
             (on-press tap-vkey activate-callum)
             (on-release tap-vkey activate-callum))
  rme (multi nop2
             (on-press tap-vkey activate-callum)
             (on-release tap-vkey activate-callum)))
        ",
        "d:lmet t:10 d:a u:a t:10 u:lmet t:10 d:a u:a t:10",
    )
    .to_ascii();
    assert_eq!("t:10ms dn:LAlt t:20ms dn:Kb1 t:5ms up:LAlt up:Kb1", result);
}

#[test]
fn oneshot_multi_with_chord() {
    let result = simulate(
        "(defsrc a)
         (deflayer test (multi a (one-shot 1000 C-z)))",
        "d:KeyA t:10 u:KeyA t:200 d:KeyC t:1000",
    )
    .to_ascii();
    assert_eq!(
        "dn:A dn:LCtrl dn:Z t:10ms up:A t:200ms dn:C t:5ms up:LCtrl up:Z",
        result
    );
}

#[test]
fn oneshot_multi_with_layer() {
    let result = simulate(
        "(defsrc a)
         (deflayer l1 (multi a (one-shot 100 (layer-while-held l2))))
         (deflayer l2 b)
        ",
        "d:KeyA t:10 u:KeyA t:10 d:KeyA t:10 u:KeyA t:1000",
    )
    .to_ascii();
    assert_eq!("dn:A t:10ms up:A t:10ms dn:B t:10ms up:B", result);
}

#[test]
fn oneshot_end_keeps_held_activator_key() {
    // On layer `nav`, `d` is a one-shot. On `base`, the same key is something else.
    // It must stay active while it is held, also after the one-shot has ended.
    for (variant, base_action, expected) in [
        (
            "one-shot-press",
            "d",
            "dn:D t:5ms up:LShift t:95ms dn:P t:20ms up:P t:100ms up:D",
        ),
        (
            "one-shot-release",
            "d",
            "dn:D t:100ms dn:P t:20ms up:P t:1ms up:LShift t:99ms up:D",
        ),
        (
            "one-shot-press",
            "(multi d (layer-while-held num))",
            "dn:D t:5ms up:LShift t:95ms dn:Kb9 t:20ms up:Kb9 t:100ms up:D",
        ),
    ] {
        let cfg = format!(
            "(defsrc tab d p)
             (deflayer base (layer-while-held nav) {base_action} p)
             (deflayer nav _ ({variant} 2000 lsft) _)
             (deflayer num _ _ 9)"
        );
        let result = simulate(
            cfg.as_str(),
            "d:tab t:10 d:d t:10 u:d t:10 u:tab t:10 \
             d:d t:100 d:p t:20 u:p t:100 u:d t:100",
        )
        .to_ascii();
        assert_eq!(
            format!("t:10ms dn:LShift t:30ms {expected}"),
            result,
            "{variant} {base_action}"
        );
    }
}

#[test]
fn oneshot_end_releases_same_key_of_multi() {
    let result = simulate(
        "(defsrc a p)
         (deflayer base (multi lsft (one-shot 500 lsft)) p)",
        "d:a t:10 u:a t:50 d:p t:20 u:p t:20 d:p t:20 u:p t:100",
    )
    .to_ascii();
    assert_eq!(
        "dn:LShift t:60ms dn:P t:5ms up:LShift t:15ms up:P t:20ms dn:P t:20ms up:P",
        result
    );
}

#[test]
fn oneshot_release_activator_repressed_on_other_layer() {
    // Regression test for #2049.
    // `tab` momentarily activates the `nav` layer where `d` is a
    // `one-shot-release lalt`. After leaving `nav`, re-pressing the same
    // physical `d` key (now a normal key on `base`) and releasing it must
    // terminate the one-shot. Previously LAlt leaked onto every subsequent
    // key (here `p`) until the 2000ms timeout.
    let result = simulate(
        "(defsrc tab d p)
         (deflayer base (layer-while-held nav) d p)
         (deflayer nav _ (one-shot-release 2000 lalt) _)",
        "d:Tab t:10 d:KeyD t:10 u:KeyD t:10 u:Tab t:10 \
         d:KeyD t:10 u:KeyD t:10 d:KeyP t:10 u:KeyP t:10",
    )
    .to_ascii();
    assert_eq!(
        "t:10ms dn:LAlt t:30ms dn:D t:10ms up:LAlt up:D t:10ms dn:P t:10ms up:P",
        result
    );
}

/// Chord `a`+`s` activates `action`, all other keys are normal keys.
fn cfg_oneshot_in_chord(action: &str) -> String {
    format!(
        "(defsrc a s d)
         (deflayer base (chord c a) (chord c s) d)
         (defchords c 100 (a) a (s) s (a s) {action})"
    )
}

#[test]
fn oneshot_pcancel_in_chord_applies_to_next_key() {
    // The action of a chord is activated for every coordinate of the chord.
    // This must not count as a re-press, which ends the pcancel variants.
    for (action, end) in [
        (
            "(one-shot-press-pcancel 3000 lsft)",
            "t:5ms up:LShift up:LShift t:45ms up:D",
        ),
        (
            "(multi nop0 (one-shot-press-pcancel 3000 lsft))",
            "t:5ms up:LShift up:LShift t:45ms up:D",
        ),
        (
            "(one-shot-release-pcancel 3000 lsft)",
            "t:50ms up:D t:1ms up:LShift up:LShift",
        ),
    ] {
        let result = simulate(
            cfg_oneshot_in_chord(action).as_str(),
            "d:a t:10 d:s t:50 u:a t:10 u:s t:200 d:d t:50 u:d t:100",
        )
        .to_ascii();
        assert_eq!(
            format!("t:10ms dn:LShift t:260ms dn:D {end}"),
            result,
            "{action}"
        );
    }
}

#[test]
fn oneshot_multi_in_chord_applies_to_next_key() {
    // Replicating the actions of a `multi` for the other coordinates of a
    // chord must not count as a new press that ends the one-shot.
    for (action, expected) in [
        (
            "(multi nop0 (one-shot-release 3000 lsft))",
            "t:10ms dn:LShift t:260ms dn:D t:50ms up:D t:1ms up:LShift up:LShift",
        ),
        (
            "(multi nop0 (one-shot-release-pcancel 3000 lsft))",
            "t:10ms dn:LShift t:260ms dn:D t:50ms up:D t:1ms up:LShift up:LShift",
        ),
    ] {
        let result = simulate(
            cfg_oneshot_in_chord(action).as_str(),
            "d:a t:10 d:s t:50 u:a t:10 u:s t:200 d:d t:50 u:d t:100",
        )
        .to_ascii();
        assert_eq!(expected, result, "{action}");
    }
    // Re-pressing the pcancel chord still cancels the one-shot.
    let result = simulate(
        cfg_oneshot_in_chord("(multi nop0 (one-shot-release-pcancel 3000 lsft))").as_str(),
        "d:a t:10 d:s t:50 u:a t:10 u:s t:200 \
         d:a t:10 d:s t:50 u:a t:10 u:s t:200 \
         d:d t:50 u:d t:100",
    )
    .to_ascii();
    assert_eq!(
        "t:10ms dn:LShift t:330ms up:LShift up:LShift t:200ms dn:D t:50ms up:D",
        result
    );
}

#[test]
fn oneshot_pcancel_in_chord_ends_on_repress_of_chord() {
    for action in [
        "(one-shot-press-pcancel 3000 lsft)",
        "(one-shot-release-pcancel 3000 lsft)",
    ] {
        let result = simulate(
            cfg_oneshot_in_chord(action).as_str(),
            "d:a t:10 d:s t:50 u:a t:10 u:s t:200 \
             d:a t:10 d:s t:50 u:a t:10 u:s t:200 \
             d:d t:50 u:d t:100",
        )
        .to_ascii();
        assert_eq!(
            "t:10ms dn:LShift t:330ms up:LShift up:LShift t:200ms dn:D t:50ms up:D", result,
            "{action}"
        );
    }
}
