use dashmap::DashMap;
use std::time::Duration;
use tokio::sync::oneshot;

/// Prompt payload delivered from incoming user messages to awaiting workflows
/// (replaces Python's `pyromod` `client.listen()`).
#[derive(Debug, Clone)]
pub struct PromptInput {
    pub user_id: i64,
    pub chat_id: i64,
    pub message_id: i32,
    pub text: String,
    pub is_cancelled: bool,
}

#[derive(Default)]
pub struct InputListener {
    waiters: DashMap<i64, oneshot::Sender<PromptInput>>,
}

impl InputListener {
    pub fn new() -> Self {
        Self::default()
    }

    /// Wait for the next private text message from `user_id` up to `timeout`.
    pub async fn wait_for_text(&self, user_id: i64, timeout: Duration) -> Option<PromptInput> {
        let (tx, rx) = oneshot::channel();
        self.waiters.insert(user_id, tx);
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(val)) => Some(val),
            _ => {
                self.waiters.remove(&user_id);
                None
            }
        }
    }

    /// Attempts to route an incoming private message to an active waiter.
    /// Returns `true` if consumed by a pending prompt workflow.
    pub fn try_deliver(&self, input: PromptInput) -> bool {
        if let Some((_, tx)) = self.waiters.remove(&input.user_id) {
            return tx.send(input).is_ok();
        }
        false
    }

    pub fn cancel(&self, user_id: i64) {
        self.waiters.remove(&user_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn delivers_prompt_input_without_polling() {
        let listener = std::sync::Arc::new(InputListener::new());
        let l2 = std::sync::Arc::clone(&listener);
        let waiter =
            tokio::spawn(async move { l2.wait_for_text(42, Duration::from_secs(2)).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(listener.try_deliver(PromptInput {
            user_id: 42,
            chat_id: 42,
            message_id: 7,
            text: "New_Name.mkv".to_string(),
            is_cancelled: false,
        }));
        let res = waiter.await.unwrap().expect("received prompt");
        assert_eq!(res.text, "New_Name.mkv");
    }
}
