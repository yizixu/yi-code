use crate::{
    agent::Agent,
    cli,
    i18n::t,
    store::{Conversation, Group, GroupMember, Library},
};
use anyhow::{Context, Result, bail, ensure};

pub fn new_member(
    library: &Library,
    group: &Group,
    agent: Option<cli::ProviderName>,
    bot: Option<uuid::Uuid>,
    name: Option<&str>,
) -> Result<(GroupMember, Conversation)> {
    let (agent, base) = match (agent, bot) {
        (Some(agent), None) => {
            let agent = Agent::from(agent);
            (agent, agent.name())
        }
        (None, Some(id)) => {
            let bot = library
                .global_bot(id)
                .context(t("Bot not found", "找不到指定 Bot"))?;
            (bot.agent, bot.name.as_str())
        }
        _ => bail!(t(
            "Specify either --agent or --bot, but not both",
            "请指定 --agent 或 --bot，且只能选择其一"
        )),
    };
    let name = match name {
        Some(name) => GroupMember::validate_name(name)?.to_owned(),
        None => GroupMember::default_name(
            base,
            agent,
            group
                .members
                .iter()
                .map(|m| m.name.to_lowercase())
                .collect(),
        ),
    };
    let slug = GroupMember::new_slug();
    let task =
        Conversation::group_member(slug.clone(), format!("{} · {name}", group.name), agent, bot);
    Ok((GroupMember { slug, name }, task))
}

pub fn validate_change(
    group: &Group,
    next: Option<&Group>,
    pending: impl Fn(&str) -> bool,
    busy: impl Fn(&str) -> bool,
) -> Result<()> {
    for member in &group.members {
        let retained = next.is_some_and(|g| g.members.iter().any(|m| m.slug == member.slug));
        ensure!(
            !pending(&member.slug) && (retained || !busy(&member.slug)),
            crate::tf!(
                "Group member \"{}\" is running; please stop it or wait for the task to finish",
                "群成员「{}」正在运行，请先停止或等待任务完成",
                member.name
            )
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_round_blocks_edits_and_busy_member_blocks_removal() -> Result<()> {
        let mut group = Group {
            id: uuid::Uuid::new_v4(),
            name: "讨论".into(),
            host: None,
            members: vec![GroupMember {
                slug: "member".into(),
                name: "甲".into(),
            }],
        };
        let retained = group.clone();
        let busy = |slug: &str| slug == "member";
        assert!(validate_change(&group, Some(&retained), busy, |_| false).is_err());
        validate_change(&group, Some(&retained), |_| false, busy)?;
        assert!(validate_change(&group, None, |_| false, busy).is_err());
        group.members.clear();
        assert!(validate_change(&retained, Some(&group), |_| false, busy).is_err());
        Ok(())
    }
}
