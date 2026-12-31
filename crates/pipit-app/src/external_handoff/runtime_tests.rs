use super::*;
use pipit_core::external_tools::{
    ExternalToolRequest, TOOL_COMMUNICATION_VERSION, TemporaryCredential, ToolResult,
    ToolResultCode,
};
#[cfg(target_os = "macos")]
use pipit_plugin_ipc::macos::Endpoint;
#[cfg(windows)]
use pipit_plugin_ipc::windows::Endpoint;
use pipit_plugin_ipc::{
    PeerHello, PeerRole, ServerHello, now_ms, read_frame, write_frame, write_frame_bytes,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
#[cfg(target_os = "macos")]
type TestClient = tokio::net::UnixStream;
#[cfg(windows)]
type TestClient = tokio::net::windows::named_pipe::NamedPipeClient;

static TEST_ENDPOINT: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn endpoint_guard() -> std::sync::MutexGuard<'static, ()> {
    TEST_ENDPOINT
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

fn setup(
    capacity: usize,
) -> (
    std::sync::MutexGuard<'static, ()>,
    WorkbenchInstance,
    ServiceConfig,
    mpsc::Receiver<HandoffRequest>,
    mpsc::Receiver<WorkbenchControl>,
) {
    let guard = endpoint_guard();
    let main_path = std::env::current_exe().unwrap();
    let (control_tx, controls) = mpsc::channel(4);
    let config = ServiceConfig {
        main_path,
        control_tx,
        verify_plugin: Arc::new(|_| Ok(Box::new(()))),
    };
    let (sender, inbox) = mpsc::channel(capacity);
    let instance = match start(&tokio::runtime::Handle::current(), config.clone(), sender).unwrap()
    {
        StartOutcome::Primary(instance) => instance,
        StartOutcome::Existing => panic!("fresh installation already owns a workspace"),
    };
    (guard, instance, config, inbox, controls)
}

fn request(tool: ToolId) -> ExternalToolRequest {
    ExternalToolRequest::new(
        tool,
        "gateway.invalid".into(),
        2222,
        "temporary-user".into(),
        "sample".into(),
        Some(TemporaryCredential::password("simulated-one-use-value")),
        now_ms(),
    )
    .unwrap()
}

#[cfg(windows)]
async fn try_open(endpoint: &Endpoint) -> Option<TestClient> {
    endpoint.open_client().ok()
}

#[cfg(target_os = "macos")]
async fn try_open(endpoint: &Endpoint) -> Option<TestClient> {
    endpoint.open_client().await.ok()
}

async fn connect(config: &ServiceConfig) -> TestClient {
    let endpoint = Endpoint::new(&config.main_path).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(client) = try_open(&endpoint).await {
            endpoint.verify_server(&client).unwrap();
            return client;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "local test endpoint did not listen"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn submit(config: &ServiceConfig, request: &ExternalToolRequest) -> TestClient {
    let mut pipe = connect(config).await;
    write_frame(
        &mut pipe,
        &PeerHello {
            communication_version: TOOL_COMMUNICATION_VERSION,
            request_id: request.request_id,
            role: PeerRole::Tool(request.tool_id),
        },
    )
    .await
    .unwrap();
    let hello: ServerHello =
        tokio::time::timeout(Duration::from_secs(2), read_frame(&mut pipe, 1024))
            .await
            .unwrap()
            .unwrap();
    assert!(hello.accepted);
    let bytes = request.encode_wire().unwrap();
    write_frame_bytes(&mut pipe, &bytes).await.unwrap();
    pipe
}

async fn result(pipe: &mut TestClient) -> ToolResult {
    tokio::time::timeout(Duration::from_secs(2), read_frame(pipe, 1024))
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn callers_share_one_endpoint_but_confirmation_and_results_are_isolated() {
    let (_guard, _instance, config, mut inbox, _controls) = setup(4);
    let first = request(ToolId::Putty);
    let second = request(ToolId::Winscp);
    let mut first_pipe = submit(&config, &first).await;
    let mut second_pipe = submit(&config, &second).await;
    let first_ui = inbox.recv().await.unwrap();
    let second_ui = inbox.recv().await.unwrap();
    assert_eq!(first_ui.request.request_id, first.request_id);
    assert_eq!(second_ui.request.request_id, second.request_id);
    assert!(!first_ui.reply.snapshot().confirmed);
    assert!(!second_ui.reply.snapshot().confirmed);
    assert!(first_ui.reply.mark_confirmed());
    assert!(!first_ui.reply.mark_confirmed());
    let first_session = Uuid::new_v4();
    first_ui
        .reply
        .finish(ToolResultCode::Completed, Some(first_session));
    let first_result = result(&mut first_pipe).await;
    assert_eq!(first_result.code.exit_code(), 0);
    assert_eq!(first_result.session_id, Some(first_session));
    drop(first_pipe);
    assert!(!first_ui.reply.is_cancelled());
    assert!(second_ui.reply.snapshot().result.is_none());
    second_ui.reply.finish(ToolResultCode::Rejected, None);
    assert_ne!(result(&mut second_pipe).await.code.exit_code(), 0);
}

#[tokio::test]
async fn queue_overflow_and_duplicate_messages_never_create_extra_ui_requests() {
    let (_guard, _instance, config, mut inbox, _controls) = setup(1);
    let first = request(ToolId::Putty);
    let mut first_pipe = submit(&config, &first).await;
    while inbox.is_empty() {
        tokio::task::yield_now().await;
    }
    let mut duplicate = submit(&config, &first).await;
    assert_eq!(
        result(&mut duplicate).await.code,
        ToolResultCode::InvalidRequest
    );
    let mut excess = submit(&config, &request(ToolId::Xshell)).await;
    assert_eq!(result(&mut excess).await.code, ToolResultCode::QueueFull);
    assert_eq!(inbox.len(), 1);
    let ui = inbox.recv().await.unwrap();
    ui.reply.finish(ToolResultCode::Cancelled, None);
    assert_eq!(
        result(&mut first_pipe).await.code,
        ToolResultCode::Cancelled
    );
}

#[tokio::test]
async fn expired_and_disconnected_callers_revoke_their_own_pending_request() {
    let (_guard, _instance, config, mut inbox, _controls) = setup(4);
    let mut expiring = request(ToolId::Putty);
    expiring.expires_at_ms = now_ms() + 100;
    let mut expiring_pipe = submit(&config, &expiring).await;
    let expired_ui = inbox.recv().await.unwrap();
    assert_eq!(
        result(&mut expiring_pipe).await.code,
        ToolResultCode::Expired
    );
    assert!(expired_ui.reply.is_cancelled());
    assert!(!expired_ui.reply.mark_confirmed());
    let caller = submit(&config, &request(ToolId::Winscp)).await;
    let disconnected_ui = inbox.recv().await.unwrap();
    drop(caller);
    tokio::time::timeout(Duration::from_secs(2), disconnected_ui.reply.cancelled())
        .await
        .unwrap();
    assert!(!disconnected_ui.reply.mark_confirmed());
    assert_eq!(
        disconnected_ui.reply.snapshot().result.unwrap().code,
        ToolResultCode::CallerDisconnected
    );
}

#[tokio::test]
async fn unsupported_protocol_is_rejected_before_the_secret_frame() {
    let (_guard, _instance, config, inbox, _controls) = setup(1);
    let mut pipe = connect(&config).await;
    write_frame(
        &mut pipe,
        &PeerHello {
            communication_version: TOOL_COMMUNICATION_VERSION + 1,
            request_id: Uuid::new_v4(),
            role: PeerRole::Tool(ToolId::Putty),
        },
    )
    .await
    .unwrap();
    let hello: ServerHello = read_frame(&mut pipe, 1024).await.unwrap();
    assert!(!hello.accepted);
    assert!(inbox.is_empty());
}

#[tokio::test]
async fn normal_urls_use_the_app_control_path_and_keep_password_rejection() {
    let (_guard, _instance, config, inbox, mut controls) = setup(1);
    let url = "ssh://ops:simulated-password@gateway.invalid:2222";
    forward_control(&config, WorkbenchControl::OpenUrl(url.into()))
        .await
        .unwrap();
    let WorkbenchControl::OpenUrl(received) = controls.recv().await.unwrap() else {
        panic!("normal URL was not routed to URL handler");
    };
    assert!(pipit_core::parse_external_connection(&received, "").is_none());
    assert!(inbox.is_empty());
}

#[tokio::test]
async fn another_thread_observes_the_primary_instance_lock() {
    let (_guard, _instance, config, _inbox, _controls) = setup(1);
    let runtime = tokio::runtime::Handle::current();
    let (inbox, _receiver) = mpsc::channel(1);
    let existing = std::thread::spawn(move || {
        matches!(start(&runtime, config, inbox), Ok(StartOutcome::Existing))
    })
    .join()
    .unwrap();
    assert!(existing);
}

#[tokio::test]
async fn confirmed_caller_can_exit_without_cancelling_or_releasing_the_ui_session() {
    struct Lease(Arc<AtomicUsize>);
    impl Drop for Lease {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let _guard = endpoint_guard();
    let released = Arc::new(AtomicUsize::new(0));
    let main_path = std::env::current_exe().unwrap();
    let (control_tx, _controls) = mpsc::channel(1);
    let counter = released.clone();
    let config = ServiceConfig {
        main_path,
        control_tx,
        verify_plugin: Arc::new(move |_| Ok(Box::new(Lease(counter.clone())))),
    };
    let (sender, mut inbox) = mpsc::channel(1);
    let StartOutcome::Primary(_instance) =
        start(&tokio::runtime::Handle::current(), config.clone(), sender).unwrap()
    else {
        panic!("expected primary");
    };
    let pipe = submit(&config, &request(ToolId::Putty)).await;
    let ui = inbox.recv().await.unwrap();
    assert!(ui.reply.mark_confirmed());
    drop(pipe);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!ui.reply.is_cancelled());
    assert!(ui.reply.snapshot().result.is_none());
    assert_eq!(released.load(Ordering::SeqCst), 0);
    assert!(
        ui.reply
            .finish(ToolResultCode::Completed, Some(Uuid::new_v4()))
    );
    drop(ui);
    tokio::task::yield_now().await;
    assert_eq!(released.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn disabled_plugin_is_rejected_without_entering_the_queue_or_holding_a_lease() {
    let _guard = endpoint_guard();
    let main_path = std::env::current_exe().unwrap();
    let (control_tx, _controls) = mpsc::channel(1);
    let config = ServiceConfig {
        main_path,
        control_tx,
        verify_plugin: Arc::new(|_| Err(ToolResultCode::PluginUnavailable)),
    };
    let (sender, inbox) = mpsc::channel(4);
    let _instance = match start(&tokio::runtime::Handle::current(), config.clone(), sender).unwrap()
    {
        StartOutcome::Primary(instance) => instance,
        StartOutcome::Existing => panic!("fresh installation already owns a workspace"),
    };
    let mut pipe = submit(&config, &request(ToolId::Putty)).await;
    assert_eq!(
        result(&mut pipe).await.code,
        ToolResultCode::PluginUnavailable
    );
    assert!(inbox.is_empty());
}

#[tokio::test]
async fn same_user_callers_are_queued_without_plugin_path_or_binding_registration() {
    let (_guard, _instance, config, mut inbox, _controls) = setup(1);
    let request = request(ToolId::Putty);
    let _pipe = submit(&config, &request).await;
    let queued = inbox.recv().await.unwrap();
    assert_eq!(queued.request.request_id, request.request_id);
    assert!(!queued.reply.snapshot().confirmed);
}
