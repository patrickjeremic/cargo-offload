use super::*;

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

#[test]
fn routine_changes_wait_for_the_publish_interval() {
    let mut throttle = Throttle::default();
    assert_eq!(throttle.decide(ms(1_000), Urgency::Routine), PublishAt::Now);
    assert_eq!(
        throttle.decide(ms(1_100), Urgency::Routine),
        PublishAt::After(ms(150))
    );
    assert_eq!(
        throttle.decide(ms(1_249), Urgency::Routine),
        PublishAt::After(ms(1))
    );
    assert_eq!(throttle.decide(ms(1_250), Urgency::Routine), PublishAt::Now);
    assert_eq!(
        throttle.decide(ms(1_250), Urgency::Routine),
        PublishAt::After(PUBLISH_INTERVAL)
    );
}

#[test]
fn a_phase_change_publishes_at_once_and_restarts_the_interval() {
    let mut throttle = Throttle::default();
    assert_eq!(throttle.decide(ms(0), Urgency::Routine), PublishAt::Now);
    assert_eq!(throttle.decide(ms(10), Urgency::Immediate), PublishAt::Now);
    assert_eq!(
        throttle.decide(ms(20), Urgency::Routine),
        PublishAt::After(ms(240))
    );
}
