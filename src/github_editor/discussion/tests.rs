use super::*;
use crate::github_editor::contract::PublicationTarget;

#[test]
fn final_post_requires_visible_decision_material_and_links_to_recorded_reviews() {
    let proposal = "Decision\n\n<details><summary>Evidence</summary>\n\nReport\n\n</details>";
    assert!(check_final("Latest review only", true).is_err());
    assert!(check_final(proposal, false).is_ok());
    assert!(check_final(proposal, true).is_err());
    let linked = format!("[Review]({{{{comment:round1}}}})\n\n{proposal}");
    assert!(check_final(&linked, true).is_ok());
    assert!(check_final(&linked.replace("</details>", ""), true).is_err());
}

fn comment(key: &str, parent: Option<&str>) -> EditorComment {
    EditorComment {
        key: Some(key.to_owned()),
        body: format!("Proposal {key}"),
        reply_to: parent.map(str::to_owned),
    }
}
fn remote(c: &EditorComment) -> Value {
    json!({"id":format!("id-{}",c.key()),"author":{"databaseId":42},"discussion":{"id":"D"},
           "replyTo":c.reply_to.as_ref().map(|k|json!({"id":format!("id-{k}")})),
           "body":c.marked_body(),"url":format!("https://github.com/a/b/discussions/9#discussioncomment-{}",if c.reply_to.is_some(){2}else{1})})
}
fn page(nodes: Vec<Value>, more: bool) -> Value {
    json!({"node":{"page":{"nodes":nodes,"pageInfo":{"hasNextPage":more,"endCursor":"next"}}}})
}

#[test]
fn published_thread_resolves_links_and_recovers_after_lost_reply_receipt() -> Result<()> {
    let batch = [
        comment("review1", None),
        comment("revision1", Some("review1")),
    ];
    let body = "[review]({{comment:review1}}) [fix]({{comment:revision1}})";
    let mut h = Threads::default();
    assert_eq!(h.plan(&batch, body)?, "[review](#) [fix](#)");
    let mut writes = 0;
    let result=h.publish(&mut |op,_,v|match op {
        "AddEditorDiscussionComment"=>{
            let input=&v["input"];
            assert_eq!(input["discussionId"],"D");
            assert_eq!(input["body"],batch[writes].marked_body());
            if writes==0 {assert!(input.get("replyToId").is_none())}else{assert_eq!(input["replyToId"],"id-review1")}
            writes+=1;
            Ok(json!({"addDiscussionComment":{"comment":{"id":remote(&batch[writes-1])["id"]}}}))
        }
        "VerifyEditorComment" if writes==1=>Ok(json!({"node":remote(&batch[0])})),
        "VerifyEditorComment"=>anyhow::bail!("lost response"),
        _=>panic!("unexpected {op}"),
    },"D",42,&batch,body);
    assert!(result.unwrap_err().to_string().contains("lost response"));
    assert_eq!(writes, 2);

    let mut retry = Threads::default();
    let mut impersonator = remote(&batch[0]);
    impersonator["author"]["databaseId"] = json!(999);
    let mut root = remote(&batch[0]);
    root["replies"] = json!({"totalCount":1});
    retry.scan(
        &mut |_, q, v| {
            Ok(match (v["id"].as_str(), v["after"].as_str()) {
                (Some("D"), None) => page(vec![impersonator.clone()], true),
                (Some("D"), Some("next")) => page(vec![root.clone()], false),
                (Some("id-review1"), None) => {
                    assert!(q.contains("page:replies"));
                    page(vec![remote(&batch[1])], false)
                }
                _ => panic!("unexpected page {v}"),
            })
        },
        "D",
        42,
        None,
    )?;
    retry.plan(&batch, body)?;
    let linked = retry.publish(
        &mut |_, _, _| panic!("duplicate mutation"),
        "D",
        42,
        &batch,
        body,
    )?;
    assert_eq!(
        linked,
        "[review](https://github.com/a/b/discussions/9#discussioncomment-1) [fix](https://github.com/a/b/discussions/9#discussioncomment-2)"
    );
    let mut changed = batch[1].clone();
    changed.body.push_str(" revised");
    assert!(retry.plan(&[changed], body).is_err());
    retry.plan(&[comment("next-round", Some("review1"))], body)?;
    Ok(())
}

#[test]
fn rejects_unbound_keys_nested_replies_and_unverified_comments() -> Result<()> {
    let root = comment("choice", None);
    let reply = comment("fix", Some("choice"));
    let mut h = Threads::default();
    assert!(h.plan(std::slice::from_ref(&reply), "body").is_err());
    assert!(
        h.plan(
            &[root.clone(), reply.clone(), comment("nested", Some("fix"))],
            "body"
        )
        .is_err()
    );
    assert!(h.plan(&[], "{{comment:missing}}").is_err());
    assert!(h.plan(&[], "{{comment:unfinished").is_err());
    assert!(h.record(&remote(&root), "another", 42, None).is_err());
    assert!(h.record(&remote(&reply), "D", 42, None).is_err());
    for field in ["body", "id", "author", "discussion"] {
        let mut bad = remote(&root);
        bad[field] = Value::Null;
        let result = Threads::default().publish(
            &mut |op, _, _| {
                if op == "AddEditorDiscussionComment" {
                    Ok(json!({"addDiscussionComment":{"comment":{"id":"id-choice"}}}))
                } else {
                    Ok(json!({"node":bad}))
                }
            },
            "D",
            42,
            std::slice::from_ref(&root),
            "body",
        );
        assert!(result.is_err(), "accepted bad {field}");
    }
    assert!(reply.validate(PublicationTarget::Issue).is_err());
    assert!(
        comment("invalid key", None)
            .validate(PublicationTarget::Discussion)
            .is_err()
    );
    let plain: EditorComment = serde_json::from_value(json!({"body":"A plain update"}))?;
    plain.validate(PublicationTarget::Issue)?;
    plain.validate(PublicationTarget::Discussion)?;
    assert_eq!(marked(&plain.marked_body()).unwrap().0, plain.key());
    Ok(())
}
