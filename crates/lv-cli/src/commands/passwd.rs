use lv_api_types::auth::{AuthResponse, ChangePasswordRequest};

use crate::{client::ApiClient, config::CliConfig};

pub async fn run(client: &ApiClient) -> anyhow::Result<()> {
    let current_password = rpassword::prompt_password("Current Password: ")?;
    let new_password = rpassword::prompt_password("New Password: ")?;
    let confirm_password = rpassword::prompt_password("Confirm password: ")?;

    if new_password != confirm_password {
        return Err(anyhow::anyhow!("New and confirm passwords did not match."));
    }

    let resp: AuthResponse = client
        .post(
            "/api/v1/auth/password",
            &ChangePasswordRequest {
                current_password,
                new_password,
            },
        )
        .await?;

    // The old token stopped working along with everyone else's.
    let mut cfg = CliConfig::load()?;
    cfg.token = Some(resp.token);
    cfg.save()?;

    println!("Password changed. Every other device has been signed out. Your API tokens still work: use `lorevault tokens revoke` to stop them.");

    Ok(())
}
