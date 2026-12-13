#[cfg(test)]
mod tests {
    use crate::kanata::debounce::debounce::create_debounce_algorithm;
    use crate::kanata::{KeyEvent, OsCode};
    use crate::oskbd::KeyValue;
    use kanata_parser::cfg::debounce_algorithm::DebounceAlgorithm;
    use std::time::{Duration, Instant};

    #[test]
    fn basic_functionality() {
        let mut now = Instant::now();
        let mut out = Vec::new();
        let mut algorithm = create_debounce_algorithm(DebounceAlgorithm::SymEagerPk, 50);

        assert_eq!(algorithm.name(), DebounceAlgorithm::SymEagerPk);
        assert_eq!(algorithm.debounce_time(), 50);

        // Simulate a key press event
        let key_event = KeyEvent::new(OsCode::KEY_A, KeyValue::Press);
        let has_pending = algorithm.process_event(key_event, &mut out, now);
        assert!(has_pending, "Expected the key to be locked out");

        // Verify the press event was immediately sent
        let received_event = next_event(&mut out).expect("Expected an event");
        assert_eq!(received_event.code, key_event.code);
        assert_eq!(received_event.value, key_event.value);

        // Simulate a key release event
        let key_release = KeyEvent::new(OsCode::KEY_A, KeyValue::Release);
        let has_pending = algorithm.process_event(key_release, &mut out, now);
        assert!(has_pending);

        // Verify the release event was held back during the lockout
        assert!(out.is_empty(), "Expected no event to be sent");

        // Once the lockout ends, the release is sent and the key is locked out again
        now += Duration::from_millis(51);
        let has_pending = algorithm.tick(&mut out, now);
        assert!(has_pending);
        let release_event = next_event(&mut out).expect("Expected a release event");
        assert_eq!(release_event.code, key_release.code);
        assert_eq!(release_event.value, key_release.value);

        // Nothing changed during the second lockout
        now += Duration::from_millis(51);
        let has_pending = algorithm.tick(&mut out, now);
        assert!(!has_pending);
        assert!(out.is_empty(), "Expected no event to be sent");

        // Simulate a press event again
        let has_pending = algorithm.process_event(key_event, &mut out, now);
        assert!(has_pending);
        let received_event = next_event(&mut out).expect("Expected an event");
        assert_eq!(received_event.code, key_event.code);
        assert_eq!(received_event.value, key_event.value);
    }

    #[test]
    fn debounce_key_press() {
        let mut now = Instant::now();
        let mut out = Vec::new();
        let mut algorithm = create_debounce_algorithm(DebounceAlgorithm::SymEagerPk, 50);

        let key_event = KeyEvent::new(OsCode::KEY_A, KeyValue::Press);

        // First key press should be processed
        let has_pending = algorithm.process_event(key_event, &mut out, now);
        assert!(has_pending);
        let received_event = next_event(&mut out).expect("Expected an event");
        assert_eq!(received_event.code, key_event.code);
        assert_eq!(received_event.value, key_event.value);

        // Second key press within debounce duration should be ignored
        now += Duration::from_millis(30);
        let has_pending = algorithm.process_event(key_event, &mut out, now);
        assert!(has_pending);
        assert!(out.is_empty(), "Expected no event to be sent");
    }

    #[test]
    fn test_repeat_event() {
        let now = Instant::now();
        let mut out = Vec::new();
        let mut algorithm = create_debounce_algorithm(DebounceAlgorithm::SymEagerPk, 50);

        let repeat_event = KeyEvent::new(OsCode::KEY_A, KeyValue::Repeat);

        // Process repeat event
        let has_pending = algorithm.process_event(repeat_event, &mut out, now);
        assert!(
            !has_pending,
            "Repeat events should not create pending deadlines"
        );

        // Verify the repeat event was sent immediately
        let received_event = next_event(&mut out).expect("Expected a repeat event");
        assert_eq!(received_event.code, repeat_event.code);
        assert_eq!(received_event.value, repeat_event.value);
    }

    #[test]
    fn test_multiple_keys() {
        let mut now = Instant::now();
        let mut out = Vec::new();
        let mut algorithm = create_debounce_algorithm(DebounceAlgorithm::SymEagerPk, 50);

        let key_a_press = KeyEvent::new(OsCode::KEY_A, KeyValue::Press);
        let key_b_press = KeyEvent::new(OsCode::KEY_B, KeyValue::Press);

        // Process key A press
        algorithm.process_event(key_a_press, &mut out, now);
        let received_event = next_event(&mut out).expect("Expected a key A press event");
        assert_eq!(received_event.code, key_a_press.code);
        assert_eq!(received_event.value, key_a_press.value);

        // Process key B press
        algorithm.process_event(key_b_press, &mut out, now);
        let received_event = next_event(&mut out).expect("Expected a key B press event");
        assert_eq!(received_event.code, key_b_press.code);
        assert_eq!(received_event.value, key_b_press.value);

        // Simulate debounce duration for key A
        now += Duration::from_millis(51);
        let key_a_release = KeyEvent::new(OsCode::KEY_A, KeyValue::Release);
        algorithm.process_event(key_a_release, &mut out, now);
        let release_event = next_event(&mut out).expect("Expected a key A release event");
        assert_eq!(release_event.code, key_a_release.code);
        assert_eq!(release_event.value, key_a_release.value);
    }

    /// Takes the oldest event the algorithm let through, if any.
    fn next_event(out: &mut Vec<KeyEvent>) -> Option<KeyEvent> {
        (!out.is_empty()).then(|| out.remove(0))
    }

    fn drain(out: &mut Vec<KeyEvent>) -> Vec<(OsCode, KeyValue)> {
        out.drain(..).map(|ev| (ev.code, ev.value)).collect()
    }

    #[test]
    fn change_during_lockout_is_sent_when_it_ends() {
        let mut now = Instant::now();
        let mut out = Vec::new();
        let mut algorithm = create_debounce_algorithm(DebounceAlgorithm::SymEagerPk, 20);

        // A tap shorter than the debounce time.
        algorithm.process_event(KeyEvent::new(OsCode::KEY_A, KeyValue::Press), &mut out, now);
        let has_pending = algorithm.process_event(
            KeyEvent::new(OsCode::KEY_A, KeyValue::Release),
            &mut out,
            now,
        );
        assert!(
            has_pending,
            "the release has to be sent once the lockout ends"
        );
        assert_eq!(drain(&mut out), vec![(OsCode::KEY_A, KeyValue::Press)]);

        now += Duration::from_millis(30);
        algorithm.tick(&mut out, now);
        assert_eq!(drain(&mut out), vec![(OsCode::KEY_A, KeyValue::Release)]);
    }

    #[test]
    fn bounce_back_to_sent_state_sends_nothing() {
        let mut now = Instant::now();
        let mut out = Vec::new();
        let mut algorithm = create_debounce_algorithm(DebounceAlgorithm::SymEagerPk, 20);

        algorithm.process_event(KeyEvent::new(OsCode::KEY_A, KeyValue::Press), &mut out, now);
        algorithm.process_event(
            KeyEvent::new(OsCode::KEY_A, KeyValue::Release),
            &mut out,
            now,
        );
        algorithm.process_event(KeyEvent::new(OsCode::KEY_A, KeyValue::Press), &mut out, now);
        now += Duration::from_millis(30);
        let has_pending = algorithm.tick(&mut out, now);
        assert!(!has_pending);
        assert_eq!(drain(&mut out), vec![(OsCode::KEY_A, KeyValue::Press)]);
    }

    /// Changes whose lockouts end in one order are sent in that order, also when a late
    /// tick finds both overdue. A renewed lockout must not keep its old place in line.
    #[test]
    fn late_tick_keeps_lockout_order() {
        let trace = |ticks: &[u64]| {
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            let mut out = Vec::new();
            let mut algorithm = create_debounce_algorithm(DebounceAlgorithm::SymEagerPk, 20);
            let mut event = |ms, key, value| {
                algorithm.process_event(KeyEvent::new(key, value), &mut out, at(ms));
            };
            event(0, OsCode::KEY_A, KeyValue::Press);
            event(5, OsCode::KEY_A, KeyValue::Release);
            event(15, OsCode::KEY_B, KeyValue::Press);
            event(16, OsCode::KEY_B, KeyValue::Release);
            // A's lockout ended at 20 ms, so this sends A's release and locks A until 45 ms.
            event(25, OsCode::KEY_A, KeyValue::Press);
            // B's lockout ends at 35 ms, A's at 45 ms.
            for &ms in ticks {
                algorithm.tick(&mut out, at(ms));
            }
            drain(&mut out)
        };

        let on_time = trace(&[35, 45]);
        assert_eq!(
            on_time,
            vec![
                (OsCode::KEY_A, KeyValue::Press),
                (OsCode::KEY_B, KeyValue::Press),
                (OsCode::KEY_A, KeyValue::Release),
                (OsCode::KEY_B, KeyValue::Release),
                (OsCode::KEY_A, KeyValue::Press),
            ]
        );
        assert_eq!(trace(&[46]), on_time, "a late tick changed the order");
    }
}
