use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use teloxide::dispatching::{DefaultKey, Dispatcher, UpdateHandler};
use teloxide::prelude::*;
use teloxide::types::{ButtonRequest, KeyboardButton, KeyboardMarkup, ReplyMarkup};
use tracing::error;

use crate::config::{Config, ConfigError};
use crate::service::{self, BotAction, IncomingEvent};
use crate::state::AppState;

/// Construct a `teloxide::Bot` from configuration, validating that a bot token
/// and optional custom API URL are valid.
pub fn build_bot(config: &Config) -> Result<Bot, ConfigError> {
    let token = config
        .telegram_bot_token
        .as_deref()
        .ok_or_else(|| ConfigError::new("missing TELEGRAM_BOT_TOKEN (or TELOXIDE_TOKEN)"))?;

    let mut bot = Bot::new(token);
    if let Some(api_url) = &config.telegram_api_url {
        let parsed = url::Url::parse(api_url)
            .map_err(|err| ConfigError::new(format!("invalid TELOXIDE_API_URL '{api_url}': {err}")))?;
        bot = bot.set_api_url(parsed);
    }

    Ok(bot)
}

/// Build the `teloxide` update handler tree.
pub fn build_handler() -> UpdateHandler<teloxide::RequestError> {
    Update::filter_message().endpoint(handle_message)
}

/// Build the long-polling `Dispatcher` without installing `teloxide`'s built-in
/// Ctrl+C handler (shutdown is coordinated centrally in `server::run`).
pub fn build_dispatcher(
    bot: Bot,
    state: AppState,
) -> Dispatcher<Bot, teloxide::RequestError, DefaultKey> {
    Dispatcher::builder(bot, build_handler())
        .dependencies(dptree::deps![state])
        .build()
}

/// Handle a single incoming Telegram message in private chat.
pub async fn handle_message(bot: Bot, state: AppState, msg: Message) -> ResponseResult<()> {
    if !msg.chat.is_private() {
        return Ok(());
    }

    let Some(from) = msg.from.as_ref() else {
        return Ok(());
    };
    let Ok(telegram_user_id) = i64::try_from(from.id.0) else {
        return Ok(());
    };

    let event = if let Some(contact) = msg.contact() {
        IncomingEvent::SharedContact {
            telegram_user_id,
            contact_user_id: contact.user_id.and_then(|id| i64::try_from(id.0).ok()),
            phone_number: contact.phone_number.clone(),
        }
    } else if let Some(text) = msg.text() {
        service::classify_text_event(telegram_user_id, text)
    } else {
        return Ok(());
    };

    let db = Arc::clone(&state.db);
    let policy = state.policy;
    let now = current_unix_timestamp();

    let result = tokio::task::spawn_blocking(move || {
        let mut conn = db
            .lock()
            .map_err(|_| "database mutex poisoned".to_string())?;
        service::handle_event(&mut conn, policy, now, event).map_err(|err| err.to_string())
    })
    .await;

    let action = match result {
        Ok(Ok(action)) => action,
        Ok(Err(err)) => {
            error!(%err, "failed to process incoming Telegram message");
            return Ok(());
        }
        Err(err) => {
            error!(%err, "message processing task panicked");
            return Ok(());
        }
    };

    match action {
        BotAction::Ignore => {}
        BotAction::Reply { text } => {
            bot.send_message(msg.chat.id, text).await?;
        }
        BotAction::ReplyRequestContact { text } => {
            let keyboard = KeyboardMarkup::new([[
                KeyboardButton::new("Udostępnij numer telefonu").request(ButtonRequest::Contact),
            ]])
            .resize_keyboard()
            .one_time_keyboard();
            bot.send_message(msg.chat.id, text)
                .reply_markup(keyboard)
                .await?;
        }
        BotAction::ReplyRemoveKeyboard { text } => {
            bot.send_message(msg.chat.id, text)
                .reply_markup(ReplyMarkup::kb_remove())
                .await?;
        }
    }

    Ok(())
}

fn current_unix_timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::extract::State as AxumState;
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::{Value, json};
    use tokio::net::TcpListener;

    use super::*;
    use crate::sync::sync_from_csv_str;

    #[derive(Clone, Default)]
    struct MockTelegramState {
        calls: Arc<Mutex<Vec<Value>>>,
    }

    async fn mock_send_message(
        AxumState(mock): AxumState<MockTelegramState>,
        Json(payload): Json<Value>,
    ) -> Json<Value> {
        mock.calls.lock().unwrap().push(payload);
        Json(json!({
            "ok": true,
            "result": {
                "message_id": 1,
                "date": 1700000000,
                "chat": { "id": 12345, "type": "private" },
                "text": "ok"
            }
        }))
    }

    async fn spawn_mock_telegram_server() -> (String, MockTelegramState) {
        let mock_state = MockTelegramState::default();
        let app = Router::new()
            .route("/bottest-token/SendMessage", post(mock_send_message))
            .with_state(mock_state.clone());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        (format!("http://{addr}"), mock_state)
    }

    fn seeded_state() -> AppState {
        let state = AppState::in_memory().unwrap();
        {
            let mut conn = state.db.lock().unwrap();
            let debug_csv = include_str!("../data/directory.debug.csv");
            sync_from_csv_str(&mut conn, debug_csv).unwrap();
        }
        state
    }

    fn parse_message(value: Value) -> Message {
        serde_json::from_value(value).expect("valid Message JSON fixture")
    }

    #[test]
    fn build_bot_requires_token() {
        let cfg = Config::default();
        let err = build_bot(&cfg).unwrap_err();
        assert!(err.to_string().contains("TELEGRAM_BOT_TOKEN"));
    }

    #[tokio::test]
    async fn handles_group_ignore_verification_and_lookup_via_mock_api() {
        let (base_url, mock_state) = spawn_mock_telegram_server().await;
        let bot = Bot::new("test-token").set_api_url(url::Url::parse(&base_url).unwrap());
        let state = seeded_state();

        // 1. Group chat message must be ignored with zero API calls.
        let group_msg = parse_message(json!({
            "message_id": 1,
            "date": 1700000000,
            "chat": { "id": -1001, "type": "group", "title": "Company" },
            "from": { "id": 500, "is_bot": false, "first_name": "Jan" },
            "text": "Kowalski"
        }));
        handle_message(bot.clone(), state.clone(), group_msg)
            .await
            .unwrap();
        assert!(mock_state.calls.lock().unwrap().is_empty());

        // 2. Private /start prompts with request_contact keyboard button.
        let start_msg = parse_message(json!({
            "message_id": 2,
            "date": 1700000001,
            "chat": { "id": 500, "type": "private", "first_name": "Jan" },
            "from": { "id": 500, "is_bot": false, "first_name": "Jan" },
            "text": "/start"
        }));
        handle_message(bot.clone(), state.clone(), start_msg)
            .await
            .unwrap();
        {
            let calls = mock_state.calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(
                calls[0]["reply_markup"]["keyboard"][0][0]["request_contact"],
                json!(true)
            );
        }

        // 3. Private contact with mismatched user_id is rejected and still requests own contact.
        let spoofed_contact = parse_message(json!({
            "message_id": 3,
            "date": 1700000002,
            "chat": { "id": 500, "type": "private", "first_name": "Jan" },
            "from": { "id": 500, "is_bot": false, "first_name": "Jan" },
            "contact": {
                "phone_number": "+48601234567",
                "first_name": "Jan",
                "user_id": 999
            }
        }));
        handle_message(bot.clone(), state.clone(), spoofed_contact)
            .await
            .unwrap();
        {
            let calls = mock_state.calls.lock().unwrap();
            assert_eq!(calls.len(), 2);
            assert_eq!(
                calls[1]["reply_markup"]["keyboard"][0][0]["request_contact"],
                json!(true)
            );
        }

        // 4. Private contact with matching user_id verifies and removes keyboard.
        let valid_contact = parse_message(json!({
            "message_id": 4,
            "date": 1700000003,
            "chat": { "id": 500, "type": "private", "first_name": "Jan" },
            "from": { "id": 500, "is_bot": false, "first_name": "Jan" },
            "contact": {
                "phone_number": "+48601234567",
                "first_name": "Jan",
                "user_id": 500
            }
        }));
        handle_message(bot.clone(), state.clone(), valid_contact)
            .await
            .unwrap();
        {
            let calls = mock_state.calls.lock().unwrap();
            assert_eq!(calls.len(), 3);
            assert_eq!(calls[2]["reply_markup"]["remove_keyboard"], json!(true));
        }

        // 5. Private text query returns formatted directory lookup.
        let lookup_msg = parse_message(json!({
            "message_id": 5,
            "date": 1700000004,
            "chat": { "id": 500, "type": "private", "first_name": "Jan" },
            "from": { "id": 500, "is_bot": false, "first_name": "Jan" },
            "text": "Kowalski"
        }));
        handle_message(bot, state, lookup_msg).await.unwrap();
        {
            let calls = mock_state.calls.lock().unwrap();
            assert_eq!(calls.len(), 4);
            assert_eq!(
                calls[3]["text"],
                json!("Jan Kowalski, kom +48601234567, wew 1001")
            );
        }
    }
}
