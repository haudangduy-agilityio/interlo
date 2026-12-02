//! The two commands that fix the text of a saved caption line, and the plain
//! functions behind them. The saved line never changes: a fix is a separate
//! record (`store::Store::add_correction`).
//!
//! No store is open in the app yet (the database is not wired to the commands),
//! so a request that passes every check answers `NOT_IMPLEMENTED` and never
//! returns a line it did not keep. Refusals run in this order: the shape of the
//! input (`INVALID_INPUT`), a running meeting (`MEETING_RUNNING`), then
//! `NOT_IMPLEMENTED`. No message carries the correction text.

use crate::ipc::{
    CorrectLineArgs, CorrectedLine, ErrorCode, IpcError, IpcResult, RevertLineCorrectionArgs,
};
use serde_json::Value;
use store::CorrectionText;
use tauri::AppHandle;

use super::meeting;

/// An id that the webview sent must be text.
fn text_arg<'a>(value: &'a Value, name: &str) -> IpcResult<&'a str> {
    value
        .as_str()
        .ok_or_else(|| IpcError::invalid_input(format!("{name} must be text.")))
}

/// The input of `correct_line`. The rules of the text are the ones of
/// `store::CorrectionText`, not a copy.
fn parse_correction(
    meeting_id: &Value,
    line_id: &Value,
    text: &Value,
) -> IpcResult<CorrectLineArgs> {
    let meeting_id = text_arg(meeting_id, "Meeting id")?.to_string();
    let line_id = text_arg(line_id, "Line id")?.to_string();
    let raw = text_arg(text, "Correction text")?;
    let checked = CorrectionText::from_user_input(raw)
        .map_err(|err| IpcError::invalid_input(err.to_string()))?;
    Ok(CorrectLineArgs {
        meeting_id,
        line_id,
        text: checked.as_str().to_string(),
    })
}

/// `MEETING_RUNNING` while a meeting runs or starts: a saved line is fixed
/// after the call, not during it.
fn refuse_during_meeting(meeting_running: &dyn Fn() -> bool) -> IpcResult<()> {
    if meeting_running() {
        return Err(IpcError::new(
            ErrorCode::MeetingRunning,
            "A meeting is running.",
        ));
    }
    Ok(())
}

/// The whole `correct_line` flow with the meeting check passed in.
pub fn request_correction(
    meeting_id: &Value,
    line_id: &Value,
    text: &Value,
    meeting_running: &dyn Fn() -> bool,
) -> IpcResult<CorrectedLine> {
    parse_correction(meeting_id, line_id, text)?;
    refuse_during_meeting(meeting_running)?;
    Err(IpcError::not_implemented("Correcting a line"))
}

/// The whole `revert_line_correction` flow with the meeting check passed in.
pub fn request_revert(
    meeting_id: &Value,
    line_id: &Value,
    meeting_running: &dyn Fn() -> bool,
) -> IpcResult<()> {
    let _args = RevertLineCorrectionArgs {
        meeting_id: text_arg(meeting_id, "Meeting id")?.to_string(),
        line_id: text_arg(line_id, "Line id")?.to_string(),
    };
    refuse_during_meeting(meeting_running)?;
    Err(IpcError::not_implemented("Reverting a correction"))
}

/// The ids and the text come in as JSON values, so a value that is not text is
/// `INVALID_INPUT` and not an error of the bridge.
#[tauri::command]
pub async fn correct_line(
    app: AppHandle,
    meeting_id: Value,
    line_id: Value,
    text: Value,
) -> IpcResult<CorrectedLine> {
    request_correction(&meeting_id, &line_id, &text, &|| {
        meeting::meeting_running(&app)
    })
}

#[tauri::command]
pub async fn revert_line_correction(
    app: AppHandle,
    meeting_id: Value,
    line_id: Value,
) -> IpcResult<()> {
    request_revert(&meeting_id, &line_id, &|| meeting::meeting_running(&app))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::ErrorCode;
    use serde_json::json;

    fn idle() -> bool {
        false
    }

    fn running() -> bool {
        true
    }

    fn code(result: IpcResult<impl std::fmt::Debug>) -> ErrorCode {
        result.unwrap_err().code
    }

    #[test]
    fn bad_input_is_invalid_input() {
        let (m, l) = (json!("m1"), json!("u1"));
        // text: empty, blank, over the limit, a control character, not text
        for bad in [
            json!(""),
            json!("  \n "),
            json!("a".repeat(2_001)),
            json!("a\nb"),
            json!("a\tb"),
            json!(5),
            json!(null),
            json!({ "x": 1 }),
            json!(["x"]),
        ] {
            assert_eq!(
                code(request_correction(&m, &l, &bad, &idle)),
                ErrorCode::InvalidInput,
                "text {bad}"
            );
        }
        // ids: anything that is not text
        for bad in [
            json!(5),
            json!(null),
            json!(true),
            json!({ "x": 1 }),
            json!(["x"]),
        ] {
            assert_eq!(
                code(request_correction(&bad, &l, &json!("ok"), &idle)),
                ErrorCode::InvalidInput,
                "meeting id {bad}"
            );
            assert_eq!(
                code(request_correction(&m, &bad, &json!("ok"), &idle)),
                ErrorCode::InvalidInput,
                "line id {bad}"
            );
            assert_eq!(
                code(request_revert(&bad, &l, &idle)),
                ErrorCode::InvalidInput,
                "revert meeting id {bad}"
            );
            assert_eq!(
                code(request_revert(&m, &bad, &idle)),
                ErrorCode::InvalidInput,
                "revert line id {bad}"
            );
        }
    }

    #[test]
    fn running_meeting_answers_meeting_running() {
        let (m, l, t) = (json!("m1"), json!("u1"), json!("fixed"));

        assert_eq!(
            code(request_correction(&m, &l, &t, &running)),
            ErrorCode::MeetingRunning
        );
        assert_eq!(
            code(request_revert(&m, &l, &running)),
            ErrorCode::MeetingRunning
        );
    }

    #[test]
    fn bad_input_wins_over_a_running_meeting() {
        let (m, l) = (json!("m1"), json!("u1"));

        assert_eq!(
            code(request_correction(&m, &l, &json!(""), &running)),
            ErrorCode::InvalidInput
        );
        assert_eq!(
            code(request_correction(&json!(7), &l, &json!("fixed"), &running)),
            ErrorCode::InvalidInput
        );
        assert_eq!(
            code(request_revert(&m, &json!(null), &running)),
            ErrorCode::InvalidInput
        );
    }

    #[test]
    fn default_build_answers_not_implemented() {
        let (m, l, t) = (json!("m1"), json!("u1"), json!("fixed"));

        assert_eq!(
            code(request_correction(&m, &l, &t, &idle)),
            ErrorCode::NotImplemented
        );
        assert_eq!(
            code(request_revert(&m, &l, &idle)),
            ErrorCode::NotImplemented
        );
    }

    #[test]
    fn a_refusal_never_carries_the_text() {
        let secret = "zqx-correction-text-4410";
        let err = request_correction(
            &json!("m1"),
            &json!("u1"),
            &json!(format!("{secret}\n")),
            &idle,
        )
        .unwrap_err();
        assert!(!err.message.contains(secret), "{err:?}");
        let err =
            request_correction(&json!("m1"), &json!("u1"), &json!(secret), &running).unwrap_err();
        assert!(!format!("{err:?}").contains(secret));
        let err =
            request_correction(&json!("m1"), &json!("u1"), &json!(secret), &idle).unwrap_err();
        assert!(!format!("{err:?}").contains(secret));
    }
}
