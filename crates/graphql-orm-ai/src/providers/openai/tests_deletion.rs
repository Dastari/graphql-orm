//! Unit tests for exact OpenAI file and stored-response deletion boundaries.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::tests_support::{CountingSecrets, TestSecrets, file_mock_server};
use super::{
    OpenAiFileDeletionService, OpenAiProviderConfig, OpenAiStoredResponseDeletion,
    OpenAiStoredResponseDeletionService,
};
use crate::{
    AiError, AiProviderFileDeletionRequest, AiProviderFileDeletionService, ProviderKind, SecretRef,
};

fn stored_response_service(files_endpoint: &str) -> OpenAiStoredResponseDeletionService {
    let reference =
        SecretRef::parse("openai/response-delete-test").expect("test reference should parse");
    OpenAiStoredResponseDeletionService::for_loopback_test(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        files_endpoint.replace("/v1/files", "/v1/responses"),
    )
    .expect("stored-response deletion service should build")
}

#[tokio::test]
async fn exact_file_deletion_requires_authoritative_absence() {
    let file_id = "file-maintenance_test";
    let deleted = format!(r#"{{"id":"{file_id}","object":"file","deleted":true}}"#);
    let (endpoint, server) = file_mock_server(vec![
        ("200 OK".to_owned(), deleted),
        (
            "404 Not Found".to_owned(),
            r#"{"error":{"code":"not_found"}}"#.to_owned(),
        ),
    ])
    .await;
    let reference = SecretRef::parse("openai/file-maintenance-test")
        .expect("test secret reference should parse");
    let service = OpenAiFileDeletionService::for_loopback_test(
        "profile-openai",
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        endpoint,
    )
    .expect("file deletion service should build");
    let request = AiProviderFileDeletionRequest::new(
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        "provider_file".to_owned(),
        ProviderKind::OpenAi,
        "profile-openai".to_owned(),
        file_id.to_owned(),
    );
    let request_debug = format!("{request:?}");
    assert!(!request_debug.contains("profile-openai"));
    assert!(!request_debug.contains(file_id));

    service
        .delete_and_confirm_absent(&request)
        .await
        .expect("exact deletion plus not-found retrieval should confirm absence");
    let requests = server.await.expect("file server should finish");
    assert_eq!(
        requests,
        vec![
            format!("DELETE /v1/files/{file_id} HTTP/1.1"),
            format!("GET /v1/files/{file_id} HTTP/1.1"),
        ]
    );
    let debug = format!("{service:?}");
    assert!(!debug.contains("profile-openai"));
    assert!(!debug.contains("file-maintenance-test"));
    assert!(!debug.contains("not-a-real-key"));
}

#[tokio::test]
async fn a_file_404_never_proves_absence_even_after_recorded_expiry() {
    // A credential that now addresses another project gets the same 404
    // while the file still exists, whatever the local record says.
    for (previous, expires) in [
        (true, Some(101)),
        (true, Some(100)),
        (true, None),
        (false, Some(100)),
        (false, Some(99)),
        (false, Some(101)),
        (false, None),
    ] {
        let (endpoint, server) = file_mock_server(vec![(
            "404 Not Found".to_owned(),
            r#"{"error":{"code":"not_found"}}"#.to_owned(),
        )])
        .await;
        let reference = SecretRef::parse("openai/file-proof-test").unwrap();
        let service = OpenAiFileDeletionService::for_loopback_test(
            "profile-openai",
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            endpoint,
        )
        .unwrap();
        let request = AiProviderFileDeletionRequest::new(
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            "provider_file".to_owned(),
            ProviderKind::OpenAi,
            "profile-openai".to_owned(),
            "file-proof".to_owned(),
        )
        .with_cleanup_evidence(previous, expires, 100);
        assert!(
            service.delete_and_confirm_absent(&request).await.is_err(),
            "previous={previous}, expiry={expires:?}"
        );
        assert_eq!(
            server.await.unwrap(),
            vec!["DELETE /v1/files/file-proof HTTP/1.1"]
        );
    }
}

#[tokio::test]
async fn stored_response_deletion_requires_acknowledgement_and_confirmed_absence() {
    let (endpoint, server) = file_mock_server(vec![
        (
            "200 OK".to_owned(),
            r#"{"id":"resp_stored_1","object":"response","deleted":true}"#.to_owned(),
        ),
        (
            "404 Not Found".to_owned(),
            r#"{"error":{"code":"not_found"}}"#.to_owned(),
        ),
    ])
    .await;
    let service = stored_response_service(&endpoint);
    assert!(matches!(
        service.delete_and_confirm_absent("resp_stored_1").await,
        Ok(OpenAiStoredResponseDeletion::DeletedAndConfirmedAbsent)
    ));
    assert_eq!(
        server.await.expect("server should finish"),
        vec![
            "DELETE /v1/responses/resp_stored_1 HTTP/1.1",
            "GET /v1/responses/resp_stored_1 HTTP/1.1",
        ]
    );
    assert!(!format!("{service:?}").contains("not-a-real-key"));
}

#[tokio::test]
async fn stored_response_deletion_never_reports_unproven_absence() {
    // A first not-found is reported as unconfirmed, not as deleted.
    let (endpoint, server) = file_mock_server(vec![(
        "404 Not Found".to_owned(),
        r#"{"error":{"code":"not_found"}}"#.to_owned(),
    )])
    .await;
    assert!(matches!(
        stored_response_service(&endpoint)
            .delete_and_confirm_absent("resp_stored_1")
            .await,
        Ok(OpenAiStoredResponseDeletion::NotFoundUnconfirmed)
    ));
    assert_eq!(
        server.await.expect("server should finish"),
        vec!["DELETE /v1/responses/resp_stored_1 HTTP/1.1"]
    );

    // A mismatched or negative acknowledgement, and a response that is
    // still retrievable, all fail.
    for (acknowledgement, retrieval) in [
        (r#"{"id":"resp_other","deleted":true}"#, None),
        (r#"{"id":"resp_stored_1","deleted":false}"#, None),
        (
            r#"{"id":"resp_stored_1","deleted":true}"#,
            Some(("200 OK", r#"{"id":"resp_stored_1"}"#)),
        ),
    ] {
        let mut responses = vec![("200 OK".to_owned(), acknowledgement.to_owned())];
        if let Some((status, body)) = retrieval {
            responses.push((status.to_owned(), body.to_owned()));
        }
        let (endpoint, server) = file_mock_server(responses).await;
        assert!(matches!(
            stored_response_service(&endpoint)
                .delete_and_confirm_absent("resp_stored_1")
                .await,
            Err(AiError::ProviderFailed)
        ));
        server.await.expect("server should finish");
    }

    // A value that is not a response identifier never leaves the process.
    let service = stored_response_service("http://127.0.0.1:9/v1/files");
    for invalid in ["", "resp_", "file-abc", "resp_a/../b", "resp_a?x=1"] {
        assert!(matches!(
            service.delete_and_confirm_absent(invalid).await,
            Err(AiError::InvalidInput(_))
        ));
    }
}

#[tokio::test]
async fn the_ledger_boundary_deletes_only_its_own_profile_and_never_trusts_a_404() {
    async fn ledger_delete(
        service: OpenAiStoredResponseDeletionService,
        request: crate::AiStoredProviderResponseDeletionRequest,
    ) -> Result<(), AiError> {
        crate::AiStoredProviderResponseDeletionService::delete_and_confirm_absent(
            &service, &request,
        )
        .await
    }
    let request = |profile: &str| {
        crate::AiStoredProviderResponseDeletionRequest::new(
            ProviderKind::OpenAi,
            profile.to_owned(),
            "resp_stored_1".to_owned(),
            false,
        )
    };
    let bound = |endpoint: &str| {
        stored_response_service(endpoint)
            .with_provider_profile_id("profile-openai")
            .expect("profile should validate")
    };
    // Unbound, or bound to another profile: refused before any request.
    let unbound = stored_response_service("http://127.0.0.1:9/v1/files");
    assert!(matches!(
        ledger_delete(unbound, request("profile-openai")).await,
        Err(AiError::InvalidConfiguration(_))
    ));
    assert!(
        ledger_delete(
            bound("http://127.0.0.1:9/v1/files"),
            request("profile-other")
        )
        .await
        .is_err()
    );
    for invalid in ["", " ", "a\nb"] {
        assert!(
            stored_response_service("http://127.0.0.1:9/v1/files")
                .with_provider_profile_id(invalid)
                .is_err()
        );
    }
    let other_kind = crate::AiStoredProviderResponseDeletionRequest::new(
        ProviderKind::Anthropic,
        "profile-openai".to_owned(),
        "resp_stored_1".to_owned(),
        false,
    );
    assert!(
        ledger_delete(bound("http://127.0.0.1:9/v1/files"), other_kind)
            .await
            .is_err()
    );

    // The owned profile: acknowledged delete plus not-found retrieval.
    let (endpoint, server) = file_mock_server(vec![
        (
            "200 OK".to_owned(),
            r#"{"id":"resp_stored_1","object":"response","deleted":true}"#.to_owned(),
        ),
        (
            "404 Not Found".to_owned(),
            r#"{"error":{"code":"not_found"}}"#.to_owned(),
        ),
    ])
    .await;
    ledger_delete(bound(&endpoint), request("profile-openai"))
        .await
        .expect("confirmed deletion");
    assert_eq!(
        server.await.unwrap(),
        vec![
            "DELETE /v1/responses/resp_stored_1 HTTP/1.1",
            "GET /v1/responses/resp_stored_1 HTTP/1.1",
        ]
    );

    // A not-found answer to the delete is not proof of absence.
    let (endpoint, server) = file_mock_server(vec![(
        "404 Not Found".to_owned(),
        r#"{"error":{"code":"not_found"}}"#.to_owned(),
    )])
    .await;
    assert!(
        ledger_delete(bound(&endpoint), request("profile-openai"))
            .await
            .is_err()
    );
    server.await.unwrap();
}

#[tokio::test]
async fn first_file_404_does_not_prove_absence() {
    let (endpoint, server) = file_mock_server(vec![(
        "404 Not Found".to_owned(),
        r#"{"error":{"code":"not_found"}}"#.to_owned(),
    )])
    .await;
    let reference =
        SecretRef::parse("openai/file-absent-test").expect("test reference should parse");
    let service = OpenAiFileDeletionService::for_loopback_test(
        "profile-openai",
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        endpoint,
    )
    .expect("file deletion service should build");
    let request = AiProviderFileDeletionRequest::new(
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        "provider_file".to_owned(),
        ProviderKind::OpenAi,
        "profile-openai".to_owned(),
        "file-already_absent".to_owned(),
    );
    assert!(service.delete_and_confirm_absent(&request).await.is_err());
    assert_eq!(
        server.await.expect("file server should finish"),
        vec!["DELETE /v1/files/file-already_absent HTTP/1.1"]
    );
}

#[tokio::test]
async fn wrong_file_owner_fails_before_credential_resolution() {
    let reference =
        SecretRef::parse("openai/file-owner-test").expect("test secret reference should parse");
    let secrets = Arc::new(CountingSecrets {
        reference: reference.clone(),
        resolves: AtomicUsize::new(0),
    });
    let service = OpenAiFileDeletionService::for_loopback_test(
        "profile-openai",
        OpenAiProviderConfig::new(reference),
        secrets.clone(),
        "http://127.0.0.1:9/v1/files".to_owned(),
    )
    .expect("file deletion service should build");

    let wrong_provider = AiProviderFileDeletionRequest::new(
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        "provider_file".to_owned(),
        ProviderKind::Xai,
        "profile-openai".to_owned(),
        "file-wrong_provider".to_owned(),
    );
    assert!(matches!(
        service.delete_and_confirm_absent(&wrong_provider).await,
        Err(AiError::ProviderFailed)
    ));

    let wrong_profile = AiProviderFileDeletionRequest::new(
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        "provider_file".to_owned(),
        ProviderKind::OpenAi,
        "profile-other".to_owned(),
        "file-wrong_profile".to_owned(),
    );
    assert!(matches!(
        service.delete_and_confirm_absent(&wrong_profile).await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(secrets.resolves.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn ambiguous_file_deletion_responses_fail_closed() {
    let file_id = "file-ambiguous_test";
    let reference =
        SecretRef::parse("openai/file-ambiguous-test").expect("test reference should parse");
    let (endpoint, server) = file_mock_server(vec![(
        "200 OK".to_owned(),
        r#"{"id":"file-other","object":"file","deleted":true}"#.to_owned(),
    )])
    .await;
    let service = OpenAiFileDeletionService::for_loopback_test(
        "profile-openai",
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        endpoint,
    )
    .expect("file deletion service should build");
    let request = AiProviderFileDeletionRequest::new(
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        "provider_file".to_owned(),
        ProviderKind::OpenAi,
        "profile-openai".to_owned(),
        file_id.to_owned(),
    );
    assert!(matches!(
        service.delete_and_confirm_absent(&request).await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(
        server.await.expect("file server should finish"),
        vec![format!("DELETE /v1/files/{file_id} HTTP/1.1")]
    );

    let deleted = format!(r#"{{"id":"{file_id}","object":"file","deleted":true}}"#);
    let (endpoint, server) = file_mock_server(vec![
        ("200 OK".to_owned(), deleted),
        (
            "200 OK".to_owned(),
            r#"{"id":"file-ambiguous_test"}"#.to_owned(),
        ),
    ])
    .await;
    let reference =
        SecretRef::parse("openai/file-still-present-test").expect("test reference should parse");
    let service = OpenAiFileDeletionService::for_loopback_test(
        "profile-openai",
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        endpoint,
    )
    .expect("file deletion service should build");
    assert!(matches!(
        service.delete_and_confirm_absent(&request).await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(server.await.expect("file server should finish").len(), 2);
}
