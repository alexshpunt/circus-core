// The skills that can be installed. They lead to the texts that `circus` prints, because those fit its version.
#[test]
fn the_installable_skills_are_valid() {
    let skills = [
        ("circus-core", include_str!("../../../skills/circus-core/SKILL.md"), "circus --skill"),
        ("circus-extensions", include_str!("../../../skills/circus-extensions/SKILL.md"), "circus --skill extensions"),
    ];
    for (name, skill, command) in skills {
        let mut lines = skill.lines();
        assert_eq!(lines.next(), Some("---"));
        assert_eq!(lines.next(), Some(format!("name: {name}").as_str()));
        let description = lines.next().unwrap().strip_prefix("description: ").unwrap();
        let description: String = serde_json::from_str(description).expect("quoted YAML description");
        assert!(!description.is_empty() && description.chars().count() < 1024);
        assert_eq!(lines.next(), Some("---"));
        assert!(skill.contains(command), "{name} leads to {command}");
    }
}
