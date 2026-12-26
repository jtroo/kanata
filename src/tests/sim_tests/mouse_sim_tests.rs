use super::*;

#[test]
fn multi_mouse_button_does_multi_click_release_single_hold() {
    let result = simulate(
        "(defsrc) (deflayermap (base) a (multi mmid mmid mrgt mlft))",
        "d:a t:50 u:a t:50",
    )
    .to_ascii();
    assert_eq!(
        "out🖰:↓Mid out🖰:↑Mid t:1ms out🖰:↓Mid out🖰:↑Mid t:1ms out🖰:↓Right out🖰:↑Right t:1ms out🖰:↓Left t:50ms out🖰:↑Left",
        result
    );
}

#[test]
fn mwheel_accel_stops_decel_on_mod_press() {
    for (cfg_direction, result_direction) in [
        ("up", "Up"),
        ("down", "Down"),
        ("left", "Left"),
        ("right", "Right"),
    ]
    .iter()
    {
        // Pressing `lctl` which is a modifier immediately stops acceleration.
        let cfg = format!(
            "(defsrc)
         (deflayermap (base)
          a (mwheel-accel-{} 10 50 1.15 0.93)
          b lctl)",
            cfg_direction
        );
        let result = simulate(cfg.as_str(), "d:a t:50 u:a t:2 d:b u:b t:200").to_ascii();
        assert_eq!(
            format!(
                "scroll:{0},11 t:16ms scroll:{0},13 t:16ms scroll:{0},15 t:16ms scroll:{0},17 t:4ms \
         dn:LCtrl t:1ms up:LCtrl",
                &result_direction
            ),
            result
        );
        // Pressing `b` which is not a modifier retains stanard deceleration behaviour.
        let cfg = format!(
            "(defsrc)
         (deflayermap (base)
          a (mwheel-accel-{} 10 50 1.15 0.93))",
            cfg_direction
        )
        .to_ascii();
        let result = simulate(cfg.as_str(), "d:a t:50 u:a t:2 d:b u:b t:200").to_ascii();
        assert_eq!(
            format!(
                "scroll:{0},11 t:16ms scroll:{0},13 t:16ms scroll:{0},15 t:16ms scroll:{0},17 t:4ms \
        dn:B t:1ms up:B \
        t:11ms scroll:{0},16 t:16ms scroll:{0},15 t:16ms scroll:{0},14 t:16ms scroll:{0},13 t:16ms scroll:{0},12 t:16ms scroll:{0},11 t:16ms scroll:{0},10 t:16ms scroll:{0},9 t:16ms scroll:{0},9 t:16ms scroll:{0},8 t:16ms scroll:{0},7 t:16ms scroll:{0},7",
                result_direction
            ),
            result
        );
    }
}

#[test]
fn movemouse_accel_resets_on_direction_reversal() {
    // Regression test for #2142.
    // With `movemouse-inherit-accel-state yes`, reversing direction on the
    // same axis (accel-left held, then accel-right pressed) must reset the
    // acceleration back to the minimum distance instead of inheriting the
    // maxed-out speed, matching the fixed QMK behavior.
    let result = simulate(
        "(defcfg movemouse-inherit-accel-state yes)
         (defsrc a b)
         (deflayermap (base)
           a (movemouse-accel-left 1 3 1 4)
           b (movemouse-accel-right 1 3 1 4))",
        "d:a t:6 d:b t:6 u:a u:b t:2",
    )
    .to_ascii();
    assert_eq!(
        "out🖰:move Left,1 t:1ms out🖰:move Left,2 t:1ms out🖰:move Left,3 t:1ms out🖰:move Left,4 t:1ms out🖰:move Left,4 t:1ms out🖰:move Left,4 t:1ms out🖰:move Right,1 t:1ms out🖰:move Right,2 t:1ms out🖰:move Right,3 t:1ms out🖰:move Right,4 t:1ms out🖰:move Right,4 t:1ms out🖰:move Right,4 t:1ms out🖰:move Right,4",
        result
    );
}

#[test]
fn movemouse_accel_reversal_keeps_other_axis_inheritance() {
    // With `movemouse-inherit-accel-state yes`, a same-axis reversal must
    // still let the *other* axis be inherited from. Up is held and maxed
    // out first, then left is pressed (cross-axis inherit from up, so it
    // starts maxed), then right is pressed while left is still held (a
    // same-axis reversal on left/right). Right must reset relative to
    // left, but it can still inherit the still-active, still-maxed up
    // state, so it also starts maxed rather than ramping from the minimum.
    let result = simulate(
        "(defcfg movemouse-inherit-accel-state yes)
         (defsrc a b c)
         (deflayermap (base)
           a (movemouse-accel-up 1 3 1 4)
           b (movemouse-accel-left 1 3 1 4)
           c (movemouse-accel-right 1 3 1 4))",
        "d:a t:6 d:b t:6 d:c t:2 u:a u:b u:c t:2",
    )
    .to_ascii();
    assert_eq!(
        "out🖰:move Up,1 t:1ms out🖰:move Up,2 t:1ms out🖰:move Up,3 t:1ms out🖰:move Up,4 t:1ms out🖰:move Up,4 t:1ms out🖰:move Up,4 t:1ms out🖰:move Up,4 out🖰:move Left,4 t:1ms out🖰:move Up,4 out🖰:move Left,4 t:1ms out🖰:move Up,4 out🖰:move Left,4 t:1ms out🖰:move Up,4 out🖰:move Left,4 t:1ms out🖰:move Up,4 out🖰:move Left,4 t:1ms out🖰:move Up,4 out🖰:move Left,4 t:1ms out🖰:move Up,4 out🖰:move Right,4 t:1ms out🖰:move Up,4 out🖰:move Right,4 t:1ms out🖰:move Right,4 t:1ms out🖰:move Right,4",
        result
    );
}

#[test]
fn movemouse_release_resumes_other_held_direction() {
    // An axis tracks one movement at a time, so releasing the key that owns
    // that state used to stop the axis outright even when another movement
    // key on it was still held, leaving the held key doing nothing until it
    // was re-pressed. The still-held movement has to be resumed instead.

    // Reversed direction: left is held, right takes the axis over, and
    // releasing right goes back to moving left.
    let result = simulate(
        "(defsrc a b)
         (deflayermap (base)
           a (movemouse-left 1 5)
           b (movemouse-right 1 7))",
        "d:a t:3 d:b t:3 u:b t:3 u:a t:2",
    )
    .to_ascii();
    assert_eq!(
        "out🖰:move Left,5 t:1ms out🖰:move Left,5 t:1ms out🖰:move Left,5 t:1ms out🖰:move Right,7 t:1ms out🖰:move Right,7 t:1ms out🖰:move Right,7 t:1ms out🖰:move Left,5 t:1ms out🖰:move Left,5 t:1ms out🖰:move Left,5",
        result
    );

    // Same direction at a different distance: the slower movement is still
    // held underneath the faster one and resumes at its own distance.
    let result = simulate(
        "(defsrc a c)
         (deflayermap (base)
           a (movemouse-left 1 5)
           c (movemouse-left 1 7))",
        "d:a t:3 d:c t:3 u:c t:3 u:a t:2",
    )
    .to_ascii();
    assert_eq!(
        "out🖰:move Left,5 t:1ms out🖰:move Left,5 t:1ms out🖰:move Left,5 t:1ms out🖰:move Left,7 t:1ms out🖰:move Left,7 t:1ms out🖰:move Left,7 t:1ms out🖰:move Left,5 t:1ms out🖰:move Left,5 t:1ms out🖰:move Left,5",
        result
    );
}

#[test]
fn movemouse_accel_release_resumes_other_held_direction_from_minimum() {
    // Same resumption for accelerated movement, and the resumed direction
    // ramps from its minimum distance again rather than picking up the speed
    // built up by the movement that was just released.
    let result = simulate(
        "(defsrc a b)
         (deflayermap (base)
           a (movemouse-accel-left 1 3 1 4)
           b (movemouse-accel-right 1 3 1 4))",
        "d:a t:4 d:b t:4 u:b t:5 u:a t:2",
    )
    .to_ascii();
    assert_eq!(
        "out🖰:move Left,1 t:1ms out🖰:move Left,2 t:1ms out🖰:move Left,3 t:1ms out🖰:move Left,4 t:1ms out🖰:move Right,1 t:1ms out🖰:move Right,2 t:1ms out🖰:move Right,3 t:1ms out🖰:move Right,4 t:1ms out🖰:move Left,1 t:1ms out🖰:move Left,2 t:1ms out🖰:move Left,3 t:1ms out🖰:move Left,4 t:1ms out🖰:move Left,4",
        result
    );
}

#[test]
fn movemouse_release_leaves_the_other_axis_alone() {
    // Resuming is per axis: releasing a horizontal movement must not pick up
    // a still-held vertical one, and must not disturb it either.
    let result = simulate(
        "(defsrc u l)
         (deflayermap (base)
           u (movemouse-up 1 3)
           l (movemouse-left 1 5))",
        "d:u t:2 d:l t:2 u:l t:3 u:u t:2",
    )
    .to_ascii();
    assert_eq!(
        "out🖰:move Up,3 t:1ms out🖰:move Up,3 t:1ms out🖰:move Up,3 out🖰:move Left,5 t:1ms out🖰:move Up,3 out🖰:move Left,5 t:1ms out🖰:move Up,3 t:1ms out🖰:move Up,3 t:1ms out🖰:move Up,3",
        result
    );
}

#[test]
fn mwheel_release_resumes_other_held_direction() {
    // An axis tracks one scroll at a time, so releasing the key that owns that
    // state used to stop the axis outright even when another scroll key on it
    // was still held, leaving the held key doing nothing until it was
    // re-pressed. The still-held scroll has to be resumed instead.

    // Reversed direction: up is held, down takes the axis over, and releasing
    // down goes back to scrolling up.
    let result = simulate(
        "(defsrc a b)
         (deflayermap (base)
           a (mwheel-up 2 10)
           b (mwheel-down 2 20))",
        "d:a t:5 d:b t:5 u:b t:6 u:a t:3",
    )
    .to_ascii();
    assert_eq!(
        "scroll:Up,10 t:2ms scroll:Up,10 t:2ms scroll:Up,10 t:1ms scroll:Down,20 t:2ms scroll:Down,20 t:2ms scroll:Down,20 t:1ms scroll:Up,10 t:2ms scroll:Up,10 t:2ms scroll:Up,10",
        result
    );

    // Same direction at a different distance: the slower scroll is still held
    // underneath the faster one and resumes at its own distance.
    let result = simulate(
        "(defsrc a c)
         (deflayermap (base)
           a (mwheel-up 2 10)
           c (mwheel-up 2 30))",
        "d:a t:5 d:c t:5 u:c t:6 u:a t:3",
    )
    .to_ascii();
    assert_eq!(
        "scroll:Up,10 t:2ms scroll:Up,10 t:2ms scroll:Up,10 t:1ms scroll:Up,30 t:2ms scroll:Up,30 t:2ms scroll:Up,30 t:1ms scroll:Up,10 t:2ms scroll:Up,10 t:2ms scroll:Up,10",
        result
    );
}

#[test]
fn mwheel_release_leaves_the_other_axis_alone() {
    // Resuming is per axis: releasing a horizontal scroll must not pick up a
    // still-held vertical one, and must not disturb it either.
    let result = simulate(
        "(defsrc a b)
         (deflayermap (base)
           a (mwheel-up 2 10)
           b (mwheel-right 2 20))",
        "d:a t:4 d:b t:4 u:b t:4 u:a t:3",
    )
    .to_ascii();
    assert_eq!(
        "scroll:Up,10 t:2ms scroll:Up,10 t:2ms scroll:Up,10 scroll:Right,20 t:2ms scroll:Up,10 scroll:Right,20 t:2ms scroll:Up,10 t:2ms scroll:Up,10",
        result
    );
}

#[test]
fn mousewheel_speed_scales_scroll_while_held() {
    let cfg = "(defsrc a b c d)
         (deflayermap (base)
           a (mwheel-up 2 120)
           c (mwheel-left 2 120)
           d (mwheel-accel-up 10 50 1.15 0.93)
           b (mousewheel-speed 50))";
    let result = simulate(cfg, "d:a t:3 d:b t:4 u:b t:4 u:a t:1").to_ascii();
    assert_eq!(
        "scroll:Up,120 t:2ms scroll:Up,120 t:2ms scroll:Up,60 t:2ms scroll:Up,60 t:2ms scroll:Up,120 t:2ms scroll:Up,120",
        result
    );
    let result = simulate(cfg, "d:c t:3 d:b t:4 u:b t:4 u:c t:1").to_ascii();
    assert_eq!(
        "scroll:Left,120 t:2ms scroll:Left,120 t:2ms scroll:Left,60 t:2ms scroll:Left,60 t:2ms scroll:Left,120 t:2ms scroll:Left,120",
        result
    );
    let result = simulate(cfg, "d:d t:20 d:b t:20 u:b t:20 u:d t:1").to_ascii();
    assert_eq!(
        "scroll:Up,11 t:16ms scroll:Up,13 t:16ms scroll:Up,8 t:16ms scroll:Up,17",
        result
    );
}

#[test]
fn movemouse_accel_max_uses_max_distance_while_held() {
    let cfg = "(defsrc a b c d e)
         (deflayermap (base)
           a (movemouse-accel-left 1 6 1 7)
           b movemouse-accel-max
           c (movemouse-left 1 2)
           d (movemouse-accel-up 1 6 1 7)
           e 🖱accelmax)";
    // Held before the movement starts: max distance from the first move on.
    let result = simulate(cfg, "d:b t:5 d:a t:3 u:a t:2 u:b t:2").to_ascii();
    assert_eq!(
        "t:5ms out🖰:move Left,7 t:1ms out🖰:move Left,7 t:1ms out🖰:move Left,7",
        result
    );
    // Pressed in the middle of the ramp: the ramp continues in the background
    // and is picked up again on release.
    let result = simulate(cfg, "d:a t:2 d:b t:2 u:b t:4 u:a t:2").to_ascii();
    assert_eq!(
        "out🖰:move Left,1 t:1ms out🖰:move Left,2 t:1ms out🖰:move Left,7 t:1ms out🖰:move Left,7 t:1ms out🖰:move Left,5 t:1ms out🖰:move Left,6 t:1ms out🖰:move Left,7 t:1ms out🖰:move Left,7",
        result
    );
    // The vertical axis works the same way.
    let result = simulate(cfg, "d:d t:2 d:b t:2 u:b t:1 u:d t:2").to_ascii();
    assert_eq!(
        "out🖰:move Up,1 t:1ms out🖰:move Up,2 t:1ms out🖰:move Up,7 t:1ms out🖰:move Up,7 t:1ms out🖰:move Up,5",
        result
    );
    // Two held keys: stays active until both are released.
    let result = simulate(cfg, "d:b t:1 d:e t:1 d:a t:1 u:b t:1 u:e t:1 u:a t:2").to_ascii();
    assert_eq!(
        "t:2ms out🖰:move Left,7 t:1ms out🖰:move Left,7 t:1ms out🖰:move Left,3",
        result
    );
    // Movement without acceleration is not affected.
    let result = simulate(cfg, "d:b t:1 d:c t:2 u:c t:2 u:b t:2").to_ascii();
    assert_eq!("t:1ms out🖰:move Left,2 t:1ms out🖰:move Left,2", result);
}
