//! 连接目标的校验。

use super::*;

#[test]
fn connector_names_are_distinct_from_ssh_hosts() {
    for name in ["-Dev_9", "22", &"x".repeat(64)] {
        let target = Target::connector(name).unwrap();
        assert_eq!(target.connector_name(), name);
        assert_eq!(Target::from_id(target.as_str()), Some(target.clone()));
        assert_eq!(target.as_str(), format!("connector+{name}"));
        assert!(Target::from_id(name).is_none());
    }
    for name in [
        "",
        "a.b",
        "a/b",
        "u@h",
        "h:22",
        "a+b",
        "名",
        &"x".repeat(65),
    ] {
        assert!(Target::connector(name).is_none(), "{name}");
    }
}
