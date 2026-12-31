use super::*;

#[test]
fn use_defsrc_deflayer() {
    let result = simulate(
        r##"
         (defcfg)
         (defsrc a b c d)
         (deflayer base
            1 2 3 (layer-while-held other)
         )
         (deflayer other
            4 5 (layer-while-held src) XX
         )
         (deflayer src
            use-defsrc use-defsrc XX XX
         )
        "##,
        "d:d d:c d:b d:a t:100",
    )
    .to_ascii();
    assert_eq!("t:2ms dn:B t:1ms dn:A", result);
}

#[test]
fn use_defsrc_deflayermap() {
    const CFG: &str = "
         (defcfg process-unmapped-keys yes)
         (defsrc a b c d)
         (deflayer base
            1
            (layer-while-held othermap1)
            (layer-while-held othermap2)
            (layer-while-held othermap3)
         )
         (deflayermap (othermap1)
            a 5
            ___ use-defsrc
         )
         (deflayermap (othermap2)
            a 6
            __ use-defsrc
            _ x
         )
         (deflayermap (othermap3)
            a 7
            _ use-defsrc
            __ x
         )
        ";
    let result = simulate(CFG, "d:b d:a d:c d:e t:10").to_ascii();
    assert_eq!("t:1ms dn:Kb5 t:1ms dn:C t:1ms dn:E", result);
    let result = simulate(CFG, "d:c d:a d:c d:e t:10").to_ascii();
    assert_eq!("t:1ms dn:Kb6 t:1ms dn:X t:1ms dn:E", result);
    let result = simulate(CFG, "d:d d:a d:c d:e t:10").to_ascii();
    assert_eq!("t:1ms dn:Kb7 t:1ms dn:C t:1ms dn:X", result);
}

#[test]
fn use_defsrc_in_chordsv2_does_nothing() {
    let result = simulate(
        "
         (defcfg concurrent-tap-hold yes)
         (defsrc a b)
         (deflayer base a b)
         (defchordsv2 (a b) use-defsrc 100 all-released ())
        ",
        "d:a d:b t:50 u:a u:b t:50 d:a t:200 u:a t:50",
    )
    .no_time()
    .to_ascii();
    assert_eq!("dn:A up:A", result);
}

#[test]
fn use_defsrc_in_virtual_key_does_nothing() {
    let result = simulate(
        "
         (defsrc a)
         (defvirtualkeys v0 x v1 y v2 use-defsrc)
         (deflayer base a)
        ",
        "vk:v2:tap t:50 d:a t:50 u:a t:50",
    )
    .no_time()
    .to_ascii();
    assert_eq!("dn:A up:A", result);
}
