use super::*;

#[test]
fn nested_template() {
    let result = simulate(
        "
        (deftemplate one (v1)
         a b c $v1
        )
        (deftemplate two (v2)
         (t! one $v2)
         e f g
        )
        (defsrc        (t! two d))
        (deflayer base (t! two x))
        ",
        "d:a t:10 u:a t:10 d:d t:10 u:d t:10 d:g t:10 u:g t:10",
    )
    .no_time();
    assert_eq!("out:↓A out:↑A out:↓X out:↑X out:↓G out:↑G", result);
}

#[test]
fn nested_template_passes_list_to_conditional() {
    let result = simulate(
        "
        (deftemplate inner (key keys)
         (if-in-list $key $keys x)
         (if-not-in-list $key $keys y)
        )
        (deftemplate outer (keys)
         (t! inner a $keys)
         (t! inner b $keys)
        )
        (defsrc a b)
        (deflayer base (t! outer (a c)))
        ",
        "d:a t:10 u:a t:10 d:b t:10 u:b t:10",
    )
    .no_time()
    .to_ascii();
    assert_eq!("dn:X up:X dn:Y up:Y", result);
}
