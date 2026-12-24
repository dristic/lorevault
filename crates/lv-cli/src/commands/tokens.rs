use std::io::Write;

use lv_api_types::{
    auth::{CreateTokenRequest, CreateTokenResponse},
    users::TokenSummary,
};
use tabwriter::TabWriter;
use uuid::Uuid;

use crate::client::ApiClient;
use crate::pagination;

pub async fn list(
    client: &ApiClient,
    limit: Option<u32>,
    cursor: Option<String>,
) -> anyhow::Result<()> {
    let tokens =
        pagination::collect::<TokenSummary>(client, "/api/v1/users/me/tokens", limit, cursor)
            .await?;

    let mut tw = TabWriter::new(std::io::stdout());
    writeln!(tw, "ID\tNAME\tCREATED\tLAST USED\tEXPIRES")?;

    for token in tokens {
        let last_used = token
            .last_used
            .map(|d| d.date().to_string())
            .unwrap_or_else(|| "none".to_string());

        let expires_at = token
            .expires_at
            .map(|d| d.date().to_string())
            .unwrap_or_else(|| "none".to_string());

        writeln!(
            tw,
            "{}\t{}\t{}\t{}\t{}",
            token.id,
            token.name,
            token.created_at.date(),
            last_used,
            expires_at
        )?;
    }

    tw.flush()?;

    Ok(())
}

pub async fn create(
    client: &ApiClient,
    name: String,
    expires_in_days: Option<u32>,
) -> anyhow::Result<()> {
    let response = client
        .post::<_, CreateTokenResponse>(
            "/api/v1/auth/tokens",
            &CreateTokenRequest {
                name,
                expires_in_days,
            },
        )
        .await?;

    match response.expires_at {
        Some(at) => println!(
            "Created token {}, which expires on {}",
            response.name,
            at.date()
        ),
        None => println!("Created token {}, which never expires", response.name),
    }
    println!("Save your token since it is only printed once and can't be retrieved again");
    println!("{}", response.token);

    Ok(())
}

pub async fn revoke(client: &ApiClient, id: Uuid) -> anyhow::Result<()> {
    client
        .delete_no_content(&format!("/api/v1/users/me/tokens/{id}"))
        .await?;

    println!("Revoked token {id}, and signed out anything that signed in with it.");
    println!(
        "Repositories it was already using may stay accessible until their access is next \
         checked, which is within 24 hours unless the server sets jwt_repo_ttl_secs."
    );

    Ok(())
}
