use super::*;

const RATE: Rate = Rate { per_minute: 60, burst: 2 };

#[test]
fn a_bucket_takes_its_burst_at_once_and_then_one_token_a_refill() {
    let mut bucket = Bucket::default();
    assert!(bucket.take(1_000, RATE));
    assert!(bucket.take(1_000, RATE));
    assert!(!bucket.take(1_000, RATE), "the burst of two is spent");
    assert_eq!(bucket.wait_ms(1_000, RATE), 1_000, "a rate of 60 a minute refills a token each second");
    assert!(!bucket.take(1_999, RATE));
    assert!(bucket.take(2_000, RATE), "a token refills after a second");
    assert!(!bucket.take(2_000, RATE));
}

#[test]
fn a_bucket_refills_to_its_burst_and_no_further() {
    let mut bucket = Bucket::default();
    assert!(bucket.take(0, RATE) && bucket.take(0, RATE));
    let later = 3_600_000;
    assert!(bucket.holds(later, RATE));
    assert!(bucket.take(later, RATE) && bucket.take(later, RATE));
    assert!(!bucket.take(later, RATE), "an hour refills two tokens, the burst, not sixty");
}

#[test]
fn a_bucket_is_its_default_until_spent_and_a_failed_take_changes_nothing() {
    let mut bucket = Bucket::default();
    assert!(bucket.is_default());
    let empty = Rate { per_minute: 1, burst: 0 };
    assert!(!bucket.take(5, empty));
    assert!(bucket.is_default(), "a bucket that holds no token is left as it was");
    bucket.spend(5, RATE);
    assert_eq!(bucket, Bucket { used: 60_000, at: 5 });
}

#[test]
fn a_time_before_the_last_take_reads_as_no_time_passed() {
    let mut bucket = Bucket::default();
    assert!(bucket.take(10_000, RATE) && bucket.take(10_000, RATE));
    assert!(!bucket.take(9_000, RATE));
    assert_eq!(bucket.wait_ms(9_000, RATE), 1_000);
}
