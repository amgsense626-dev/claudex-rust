mod routes;

pub(crate) use routes::AgentModelRoutes;

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum ModelTier {
    Fast,
    Balance,
    Quality,
}

impl ModelTier {
    pub const ALL: [Self; 3] = [Self::Fast, Self::Balance, Self::Quality];

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|tier| tier.as_str().eq_ignore_ascii_case(value))
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balance => "balance",
            Self::Quality => "quality",
        }
    }

    pub fn header(self) -> &'static str {
        match self {
            Self::Fast => "Choose the model for the fast tier.",
            Self::Balance => "Choose the model for the balance tier.",
            Self::Quality => "Choose the model for the quality tier.",
        }
    }
}
