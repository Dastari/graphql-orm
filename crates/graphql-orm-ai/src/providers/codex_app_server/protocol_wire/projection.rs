use serde_json::Value;

pub(in super::super) fn project_turn_echoes(turn: &mut Value) {
    if let Some(items) = turn.get_mut("items").and_then(Value::as_array_mut) {
        for item in items {
            project_user_message(item);
        }
    }
}

pub(in super::super) fn project_thread_echoes(thread: &mut Value) {
    if let Some(thread) = thread.as_object_mut() {
        if let Some(preview) = thread.get_mut("preview") {
            *preview = Value::String(String::new());
        }
        if let Some(turns) = thread.get_mut("turns").and_then(Value::as_array_mut) {
            for turn in turns {
                project_turn_echoes(turn);
            }
        }
    }
}

pub(in super::super) fn project_user_message(item: &mut Value) {
    if item.get("type").and_then(Value::as_str) == Some("userMessage")
        && let Some(item) = item.as_object_mut()
    {
        item.retain(|key, _| {
            matches!(
                key.as_str(),
                "type" | "id" | "startedAtMs" | "completedAtMs" | "content"
            )
        });
        if let Some(content) = item.get_mut("content") {
            *content = Value::Array(Vec::new());
        }
    }
}
