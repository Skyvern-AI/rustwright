#[derive(Debug, thiserror::Error)]
pub(crate) enum SelectorError {
    #[error("{0}")]
    Syntax(String),
    #[error("{label} not allowed inside composite locators, while querying \"{selector}\"")]
    Composite {
        label: &'static str,
        selector: String,
    },
    #[error("InvalidSelectorError: {0}")]
    Attribute(String),
    #[error("Error: {0}")]
    Role(String),
}

pub const FRAME_CAPTURE: &str = "Can not capture the selector before diving into the frame. Only use * after the last frame has been selected";
pub const NTH_CAPTURE: &str = "Can't query n-th element in a request with the capture.";
