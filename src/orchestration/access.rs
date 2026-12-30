use serde_json::Value;

pub(crate) fn can_read_submission(context: &Value) -> bool {
    context["purpose"] != "independent" && context["assignment"]["independent"] != true
}
