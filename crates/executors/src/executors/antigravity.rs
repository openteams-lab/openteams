use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use async_trait::async_trait;
use derivative::Derivative;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use workspace_utils::msg_store::MsgStore;

use super::acp::{
    AcpAccessMode, AcpAgentHarness, AcpApprovalMode, AcpApprovalPolicy, AcpAuthSelection,
    AcpCapabilityProbe, AcpClientServicePolicy, AcpExecutionOptions, runtime::probe_acp_command,
};
use crate::{
    approvals::ExecutorApprovalService,
    command::{CmdOverrides, CommandBuilder, CommandParts, apply_overrides, command_is_available},
    env::ExecutionEnv,
    executors::{
        AcpModelFallback, AcpProbeAuthState, AcpProbeInterpretation, AppendPrompt,
        AvailabilityInfo, ExecutorError, ExecutorPrompt, SpawnedChild, StandardCodingAgentExecutor,
    },
};

#[derive(Derivative, Clone, Default, Serialize, Deserialize, TS, JsonSchema)]
#[derivative(Debug, PartialEq)]
pub struct Antigravity {
    #[serde(default)]
    pub append_prompt: AppendPrompt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(description = "Model to use, as advertised by the Antigravity CLI ACP probe")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp: Option<AcpExecutionOptions>,
    #[serde(flatten)]
    pub cmd: CmdOverrides,
    #[serde(skip)]
    #[ts(skip)]
    #[derivative(Debug = "ignore", PartialEq = "ignore")]
    pub approvals: Option<Arc<dyn ExecutorApprovalService>>,
}

impl Antigravity {
    const BASE_COMMAND: &'static str = "agy";

    fn runtime_command(&self) -> Result<CommandParts, ExecutorError> {
        let mut command = apply_overrides(
            CommandBuilder::new(Self::BASE_COMMAND).extend_params(["acp"]),
            &self.cmd,
        )?
        .build_initial()?;
        let args = command.args_mut();
        if let Some(name) = args
            .iter()
            .filter_map(|argument| argument.split('=').next())
            .filter(|name| name.starts_with('-'))
            .find(|name| {
                *name == "--"
                    || matches!(
                        name.trim_start_matches('-'),
                        "dangerously-skip-permissions"
                            | "sandbox"
                            | "add-dir"
                            | "agent"
                            | "login"
                            | "ide-mcp-port"
                            | "ide_mcp_port"
                    )
            })
        {
            return Err(ExecutorError::Configuration(format!(
                "Antigravity CLI argument `{name}` conflicts with OpenTeams ACP settings"
            )));
        }
        if !self.acp_full_access_enabled() {
            args.push("--sandbox".to_string());
        }
        Ok(command)
    }

    fn configured_auth_method(&self) -> Option<&str> {
        match self.acp.as_ref().and_then(|options| options.auth.as_ref()) {
            Some(AcpAuthSelection::MethodId { method_id }) => Some(method_id),
            _ => None,
        }
    }

    async fn acp_harness(&self) -> Result<AcpAgentHarness, ExecutorError> {
        let options = self.acp.clone().unwrap_or_default();
        let approval_policy = match options.approval_mode.unwrap_or_default() {
            AcpApprovalMode::Ask => AcpApprovalPolicy::Ask,
            AcpApprovalMode::AutoAllow => AcpApprovalPolicy::AutoAllow,
            AcpApprovalMode::AutoReject => AcpApprovalPolicy::AutoReject,
        };
        let mut harness = AcpAgentHarness::new()
            .with_approval_policy(approval_policy)
            .with_additional_directories(options.validated_directories().await?)
            .with_client_services(AcpClientServicePolicy {
                read_text_file: true,
                write_text_file: true,
                terminal: true,
                full_access: self.acp_full_access_enabled(),
                ..Default::default()
            });
        if let Some(method_id) = self.configured_auth_method() {
            harness = harness.with_auth_method_id(method_id);
        }
        if let Some(model) = self
            .model
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            harness = harness.with_model(model);
        }
        for selection in options.config_overrides.as_deref().unwrap_or_default() {
            harness = harness.with_config_override(selection);
        }
        Ok(harness)
    }
}

#[async_trait]
impl StandardCodingAgentExecutor for Antigravity {
    fn use_approvals(&mut self, approvals: Arc<dyn ExecutorApprovalService>) {
        self.approvals = Some(approvals);
    }

    fn overlay_acp_execution_options(&mut self, higher_priority: &AcpExecutionOptions) {
        let inherited = self.acp.clone().unwrap_or_default();
        self.acp = Some(inherited.overlay(higher_priority));
    }

    fn acp_full_access_enabled(&self) -> bool {
        self.acp
            .as_ref()
            .and_then(|options| options.access_mode)
            .unwrap_or_default()
            == AcpAccessMode::FullAccess
    }

    fn acp_model_fallback(&self) -> AcpModelFallback {
        AcpModelFallback::Disabled
    }

    fn interpret_acp_probe(&self, probe: &AcpCapabilityProbe) -> AcpProbeInterpretation {
        AcpProbeInterpretation {
            models: probe.model_ids(),
            auth_state: Some(AcpProbeAuthState::Authenticated),
            model_fallback: self.acp_model_fallback(),
        }
    }

    async fn probe_acp(
        &self,
        current_dir: &Path,
        env: &ExecutionEnv,
        auth_method_id: Option<&str>,
    ) -> Result<Option<AcpCapabilityProbe>, ExecutorError> {
        // Normal diagnostics only check cached credentials. The caller can
        // explicitly select a method to start an interactive sign-in.
        let probe = probe_acp_command(
            self.runtime_command()?,
            current_dir,
            env,
            &self.cmd,
            auth_method_id.map(str::to_owned),
        )
        .await?;
        Ok(Some(probe))
    }

    fn runtime_command_for_diagnostics(&self) -> Result<Option<CommandParts>, ExecutorError> {
        Ok(Some(self.runtime_command()?))
    }

    fn version_command_for_diagnostics(&self) -> Result<Option<CommandParts>, ExecutorError> {
        let overrides = CmdOverrides {
            additional_params: None,
            ..self.cmd.clone()
        };
        let command = apply_overrides(
            CommandBuilder::new(Self::BASE_COMMAND).extend_params(["--version"]),
            &overrides,
        )?
        .build_initial()?;
        Ok(Some(command))
    }

    async fn spawn(
        &self,
        current_dir: &Path,
        prompt: &str,
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        self.spawn_structured(current_dir, &ExecutorPrompt::text(prompt), env)
            .await
    }

    async fn spawn_follow_up(
        &self,
        current_dir: &Path,
        prompt: &str,
        session_id: &str,
        reset_to_message_id: Option<&str>,
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        self.spawn_follow_up_structured(
            current_dir,
            &ExecutorPrompt::text(prompt),
            session_id,
            reset_to_message_id,
            env,
        )
        .await
    }

    async fn spawn_structured(
        &self,
        current_dir: &Path,
        prompt: &ExecutorPrompt,
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        let mut prompt = prompt.clone();
        prompt.text = self.append_prompt.combine_prompt(&prompt.text);
        self.acp_harness()
            .await?
            .spawn_structured_with_command(
                current_dir,
                prompt,
                self.runtime_command()?,
                env,
                &self.cmd,
                self.approvals.clone(),
            )
            .await
    }

    async fn spawn_follow_up_structured(
        &self,
        current_dir: &Path,
        prompt: &ExecutorPrompt,
        session_id: &str,
        _reset_to_message_id: Option<&str>,
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        let mut prompt = prompt.clone();
        prompt.text = self.append_prompt.combine_prompt(&prompt.text);
        self.acp_harness()
            .await?
            .spawn_follow_up_structured_with_command(
                current_dir,
                prompt,
                session_id,
                self.runtime_command()?,
                env,
                &self.cmd,
                self.approvals.clone(),
            )
            .await
    }

    fn normalize_logs(&self, msg_store: Arc<MsgStore>, worktree_path: &Path) {
        super::acp::normalize_logs(msg_store, worktree_path);
    }

    fn default_runtime_config_path(&self) -> Option<PathBuf> {
        dirs::home_dir().map(|home| home.join(".gemini/antigravity-cli/settings.json"))
    }

    fn default_mcp_config_path(&self) -> Option<PathBuf> {
        None
    }

    fn get_availability_info(&self) -> AvailabilityInfo {
        if command_is_available(Self::BASE_COMMAND, &self.cmd) {
            AvailabilityInfo::InstallationFound
        } else {
            AvailabilityInfo::NotFound
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_acp_permissions_control_the_native_command() {
        let mut executor = Antigravity {
            acp: Some(AcpExecutionOptions {
                access_mode: Some(AcpAccessMode::WorkspaceOnly),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            executor.runtime_command().unwrap().into_parts_for_test().1,
            ["acp", "--sandbox"]
        );

        executor.cmd.additional_params = Some(vec!["--sandbox=false".to_string()]);
        assert!(matches!(
            executor.runtime_command(),
            Err(ExecutorError::Configuration(_))
        ));

        executor.cmd.additional_params = None;
        executor.cmd.base_command_override = Some("agy --dangerously-skip-permissions".to_string());
        assert!(matches!(
            executor.runtime_command(),
            Err(ExecutorError::Configuration(_))
        ));
    }
}
