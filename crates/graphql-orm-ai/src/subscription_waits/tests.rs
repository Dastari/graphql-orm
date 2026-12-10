use crate::GraphqlExecutionTargetId;
use crate::sha256::valid_sha256;

use super::{
    AiReplayableSubscriptionEvent, AiReplayableSubscriptionSourceDescriptor,
    AiSubscriptionReplayPosition,
};

#[test]
fn replay_position_fingerprint_detects_tampering() {
    let position = AiSubscriptionReplayPosition::new(
        serde_json::json!({"sequence": 12}),
        serde_json::json!({"head": 20}),
    )
    .expect("valid position");
    assert!(position.has_valid_fingerprint());

    let mut encoded = serde_json::to_value(position).expect("serialize position");
    encoded["cursor"]["sequence"] = serde_json::json!(13);
    let tampered: AiSubscriptionReplayPosition =
        serde_json::from_value(encoded).expect("deserialize position");
    assert!(!tampered.has_valid_fingerprint());
}

#[test]
fn boxed_event_payload_preserves_checkpoint_shape_and_round_trip() {
    let position = AiSubscriptionReplayPosition::new(
        serde_json::json!({"sequence":12}),
        serde_json::json!({"head":20}),
    )
    .unwrap();
    let data = serde_json::json!({"value":"synthetic","items":[1,2]});
    let event =
        AiReplayableSubscriptionEvent::new("event-12", position.clone(), data.clone()).unwrap();
    let encoded = event.checkpoint_value();
    assert_eq!(
        encoded,
        serde_json::json!({"eventId":"event-12","position":position,"data":data})
    );
    assert_eq!(event.data(), &data);
    assert_eq!(
        AiReplayableSubscriptionEvent::from_checkpoint_value(encoded).unwrap(),
        event
    );
}

#[test]
fn source_descriptor_is_stably_fingerprinted() {
    let target = GraphqlExecutionTargetId::parse("workshop.graphql").expect("target");
    let first = AiReplayableSubscriptionSourceDescriptor::new(
        "workshop.labour",
        "v1",
        target.clone(),
        "a".repeat(64),
    )
    .expect("descriptor");
    let second = AiReplayableSubscriptionSourceDescriptor::new(
        "workshop.labour",
        "v1",
        target,
        "a".repeat(64),
    )
    .expect("descriptor");
    assert_eq!(first, second);
    assert!(valid_sha256(first.fingerprint()));
}
