use super::*;

use crate::bail;
use crate::bail_expr;

pub(crate) fn parse_roll(ac_params: &[SExpr], s: &ParserState) -> Result<&'static KanataAction> {
    const ERR_MSG: &str = "roll expects a tag name followed by a key or action";
    if ac_params.len() != 2 {
        bail!(ERR_MSG);
    }

    let tag_name = match ac_params[0].atom(s.vars()) {
        Some(name) => name,
        None => bail_expr!(
            &ac_params[0],
            "roll tag must be a name, not a list.\n{ERR_MSG}"
        ),
    };
    let tag = {
        let mut tags = s.roll_tags.borrow_mut();
        let next_id = tags.len();
        match tags.get(tag_name) {
            Some(id) => *id,
            None => {
                let Ok(id) = u16::try_from(next_id) else {
                    bail_expr!(&ac_params[0], "too many roll tags");
                };
                tags.insert(tag_name.to_owned(), id);
                id
            }
        }
    };

    const ACTION_ERR: &str =
        "roll is only allowed to contain a key, XX, layer-while-held, or multi of these";
    let action = parse_action(&ac_params[1], s)?;
    let mut actions = vec![];
    if !collect_roll_actions(action, &mut actions) {
        bail_expr!(&ac_params[1], "{ACTION_ERR}");
    }

    // Output chords such as C-S-a are split into separate keys.
    // As a chord they would be cleared by the next key press,
    // which defeats the point of keeping them active.
    let action = match action {
        Action::MultipleKeyCodes(_) | Action::MultipleActions(_) => {
            s.a.sref(Action::MultipleActions(s.a.sref(s.a.sref_vec(actions))))
        }
        _ => action,
    };

    Ok(s.a.sref(Action::Roll(s.a.sref(Roll { tag, action }))))
}

/// Push the allowed actions into `out`, flattening chords and `multi`.
/// Returns false if `action` contains anything that is not allowed.
fn collect_roll_actions(action: &KanataAction, out: &mut Vec<KanataAction>) -> bool {
    match action {
        Action::KeyCode(_) | Action::Layer(_) | Action::NoOp => {
            out.push(*action);
            true
        }
        Action::MultipleKeyCodes(kcs) => {
            out.extend(kcs.iter().copied().map(Action::KeyCode));
            true
        }
        Action::MultipleActions(acs) => acs.iter().all(|ac| collect_roll_actions(ac, out)),
        _ => false,
    }
}
