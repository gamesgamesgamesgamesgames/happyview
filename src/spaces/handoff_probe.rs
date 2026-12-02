//! LOCAL PROBE, not for commit: checks a reference PDS's behaviour for the
//! phase c hand-off. Run with HANDOFF_PROBE_PLC / HANDOFF_PROBE_PDS set.

#[cfg(test)]
mod tests {
    use crate::spaces::writers::Writer;

    #[tokio::test]
    #[ignore]
    async fn probe_reference_pds() {
        let plc = std::env::var("HANDOFF_PROBE_PLC").unwrap();
        let pds = std::env::var("HANDOFF_PROBE_PDS").unwrap();
        let pds_did = std::env::var("HANDOFF_PROBE_PDS_DID").unwrap();
        let mut state = crate::test_support::test_state_with_pool(
            crate::test_support::migrated_memory_pool().await,
        );
        state.config.plc_url = plc.clone();
        state.config.public_url = "https://hv.example".into();
        let skey = uuid::Uuid::new_v4().simple().to_string();
        let did = crate::spaces::authority::create(
            &state,
            "did:plc:creator",
            "com.example.forum",
            &skey,
            None,
        )
        .await
        .unwrap();
        println!("space DID {did}");
        let keyring = state.config.keyring().unwrap();
        let key =
            crate::spaces::authority::signing_key(&state.db, state.db_backend, &keyring, &did)
                .await
                .unwrap()
                .unwrap();
        let http = reqwest::Client::new();
        let token = crate::auth::service_auth::sign_service_auth(
            &key,
            &did,
            &pds_did,
            "com.atproto.server.createAccount",
        )
        .unwrap();
        let suffix =
            std::env::var("HANDOFF_PROBE_HANDLE_SUFFIX").unwrap_or_else(|_| ".test".into());
        let handle = format!("sp{}{}", &skey[..8], suffix);
        {
            use base64::Engine;
            let parts: Vec<&str> = token.split('.').collect();
            let dec = |p: &str| {
                String::from_utf8(
                    base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .decode(p)
                        .unwrap(),
                )
                .unwrap()
            };
            println!("createAccount token header {}", dec(parts[0]));
            println!("createAccount token claims {}", dec(parts[1]));
        }
        let password = "probe-password-123456";
        let r = http
            .post(format!("{pds}/xrpc/com.atproto.server.createAccount"))
            .bearer_auth(&token)
            .json(&serde_json::json!({ "did": did, "handle": handle, "password": password, "email": format!("spaces+{}@example.test", &skey[..12]) }))
            .send()
            .await
            .unwrap();
        println!("createAccount {} {}", r.status(), r.text().await.unwrap());

        let r = http
            .post(format!("{pds}/xrpc/com.atproto.server.createSession"))
            .json(&serde_json::json!({ "identifier": did, "password": password }))
            .send()
            .await
            .unwrap();
        let status = r.status();
        let body: serde_json::Value = r.json().await.unwrap();
        println!(
            "createSession {status} active={:?} status={:?}",
            body["active"], body["status"]
        );
        let access = body["accessJwt"].as_str().unwrap_or_default().to_string();

        let space = format!("at:space/{did}/com.example.forum/{skey}");
        let policy = serde_json::json!({
            "$type": "com.atproto.managedspace.policy",
            "managingApp": "did:web:hv.example#happyview_spaces",
            "publishPolicy": false,
        });
        let writers = [Writer {
            repo_did: did.clone(),
            rev: "3mabc22222222".into(),
            hash: hex::decode("e5a00aa9991ac8a5ee3109844d84a55583bd20572ad3ffcd42792f3c36b183ad")
                .unwrap(),
            space_rev: "3mabc22222222".into(),
        }];
        let archive =
            crate::spaces::space_meta::serialize_space_meta(&space, &policy, &[], &writers)
                .unwrap();
        let r = http
            .post(format!("{pds}/xrpc/com.atproto.space.importSpaceMeta"))
            .bearer_auth(&access)
            .header("content-type", "application/vnd.dasl.star")
            .body(archive)
            .send()
            .await
            .unwrap();
        println!(
            "importSpaceMeta (deactivated) {} {}",
            r.status(),
            r.text().await.unwrap()
        );

        let r = http
            .get(format!(
                "{pds}/xrpc/com.atproto.identity.getRecommendedDidCredentials"
            ))
            .bearer_auth(&access)
            .send()
            .await
            .unwrap();
        let creds: serde_json::Value = r.json().await.unwrap();
        println!("recommended {}", creds);

        // Activate before the PLC switch: expected refusal.
        let r = http
            .post(format!("{pds}/xrpc/com.atproto.server.activateAccount"))
            .bearer_auth(&access)
            .send()
            .await
            .unwrap();
        println!(
            "activate before PLC {} {}",
            r.status(),
            r.text().await.unwrap()
        );

        // PLC: HappyView's key ranked above the PDS's.
        let ours = {
            let v = crate::spaces::identity::view(&state, &did).await;
            println!("view ok={}", v.is_ok());
            v.unwrap()
                .rotation_keys
                .into_iter()
                .map(|k| k.key)
                .collect::<Vec<_>>()
        };
        let mut rotation = ours.clone();
        for k in creds["rotationKeys"].as_array().unwrap() {
            rotation.push(k.as_str().unwrap().to_string());
        }
        let mut vms = serde_json::Map::new();
        for (k, v) in creds["verificationMethods"].as_object().unwrap() {
            vms.insert(k.clone(), v.clone());
        }
        let services = creds["services"].as_object().unwrap().clone();
        let edit = crate::spaces::identity::Edit::Replace(crate::spaces::identity::Changes {
            rotation_keys: Some(rotation),
            verification_methods: Some(vms),
            services: Some(services),
            also_known_as: creds["alsoKnownAs"]
                .as_array()
                .map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect()),
        });
        let prepared = crate::spaces::identity::prepare(
            &state,
            &did,
            &edit,
            crate::spaces::identity::Confirmations {
                relinquish: false,
                warnings: true,
            },
        )
        .await
        .unwrap();
        println!("summary {:?}", prepared.summary);
        crate::spaces::identity::commit(&state, "did:plc:admin", prepared)
            .await
            .unwrap();

        let r = http
            .post(format!("{pds}/xrpc/com.atproto.server.activateAccount"))
            .bearer_auth(&access)
            .send()
            .await
            .unwrap();
        println!(
            "activate after PLC {} {}",
            r.status(),
            r.text().await.unwrap()
        );

        let r = http
            .get(format!("{pds}/xrpc/com.atproto.space.getSpace"))
            .bearer_auth(&access)
            .query(&[("space", &space)])
            .send()
            .await
            .unwrap();
        println!("getSpace {} {}", r.status(), r.text().await.unwrap());

        let r = http
            .get(format!("{pds}/xrpc/com.atproto.space.getDelegationToken"))
            .bearer_auth(&access)
            .query(&[("space", &space)])
            .send()
            .await
            .unwrap();
        let status = r.status();
        let dt: serde_json::Value = r.json().await.unwrap_or_default();
        println!(
            "getDelegationToken {status} has_token={}",
            dt["token"].is_string()
        );
        if let Some(t) = dt["token"].as_str() {
            use base64::Engine;
            let parts: Vec<&str> = t.split('.').collect();
            let dec = |p: &str| {
                String::from_utf8(
                    base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .decode(p)
                        .unwrap(),
                )
                .unwrap()
            };
            println!("delegation header {}", dec(parts[0]));
            println!("delegation payload {}", dec(parts[1]));
            println!(
                "delegation sig bytes {}",
                base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(parts[2])
                    .unwrap()
                    .len()
            );
        }
        let r = http.get(format!("{plc}/{did}")).send().await.unwrap();
        println!("did doc now {}", r.text().await.unwrap());

        let cred_key = crate::spaces::authority::random_key().unwrap();
        let cred_did_key = happyview_plc::private_key_to_did_key(&cred_key.to_bytes()).unwrap();
        let r = http
            .post(format!("{pds}/xrpc/com.atproto.space.authorizeSpaceSync"))
            .json(&serde_json::json!({ "space": space, "credentialKey": cred_did_key, "delegationToken": dt["token"] }))
            .send()
            .await
            .unwrap();
        let status = r.status();
        let body = r.text().await.unwrap();
        println!(
            "authorizeSpaceSync via delegation token {status} {}",
            &body[..body.len().min(200)]
        );

        let r = http
            .post(format!("{pds}/xrpc/com.atproto.space.authorizeSpaceSync"))
            .json(&serde_json::json!({ "space": space, "credentialKey": cred_did_key }))
            .send()
            .await
            .unwrap();
        let status = r.status();
        let body = r.text().await.unwrap();
        println!(
            "authorizeSpaceSync anonymous {status} {}",
            &body[..body.len().min(300)]
        );
    }
}
