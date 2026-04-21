//! Three verification modes — one module each. All share the same
//! VerifyResult shape so the CLI can render them uniformly.

pub mod arithmetic;
pub mod http;
pub mod http_static;
pub mod loop_;
pub mod string_concat;

use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct VerifyResult {
    pub verdict: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub python_expr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baml_expr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub z3_result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counterexample: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Extra fields for loop mode: init, preserve, post discharge status
    #[serde(skip_serializing_if = "Option::is_none")]
    pub init: Option<ObligationOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preserve: Option<ObligationOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post: Option<ObligationOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invariant: Option<String>,
}

impl VerifyResult {
    pub fn err(verdict: &str, msg: impl Into<String>) -> Self {
        VerifyResult {
            verdict: verdict.into(),
            python_expr: None,
            baml_expr: None,
            z3_result: None,
            counterexample: None,
            error: Some(msg.into()),
            init: None,
            preserve: None,
            post: None,
            invariant: None,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ObligationOutcome {
    pub discharged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counterexample: Option<serde_json::Value>,
}
