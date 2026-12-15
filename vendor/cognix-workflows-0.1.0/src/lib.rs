mod specs;

pub use cognix_workflows_types::*;

use std::sync::OnceLock;

static WORKFLOWS: OnceLock<Vec<cognix_workflows_types::Workflow>> = OnceLock::new();

pub fn workflows() -> Vec<Workflow> {
    WORKFLOWS
        .get_or_init(|| {
            specs::SPECS
                .iter()
                .map(|(path, yaml)| {
                    serde_yaml::from_str(yaml)
                        .unwrap_or_else(|err| panic!("invalid workflow spec {path}: {err}"))
                })
                .collect()
        })
        .clone()
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_all_specs() {
        let workflows = super::workflows();
        assert!(!workflows.is_empty());
        assert_eq!(workflows.len(), crate::specs::SPECS.len());
    }
}
