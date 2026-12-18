//! 合并器：网络设置 + 用户覆盖 + 激活订阅 → mihomo config.yaml。
//! 语义严格遵循 plans §2 core/merger.rs；测试覆盖 plans §5 全部 14 条。

use serde_yaml::{Mapping, Value};

use crate::core::models::{NetworkSettings, Overrides, Subscription, BUILTIN_TARGETS};

/// 兜底自动组名。
pub const AUTO_GROUP_NAME: &str = "🚀 节点选择";
/// 兜底默认规则模板。
pub const DEFAULT_RULES: [&str; 2] = ["GEOIP,CN,DIRECT", "MATCH,🚀 节点选择"];

pub struct MergeContext<'a> {
    pub settings: &'a NetworkSettings,
    pub overrides: &'a Overrides,
    /// 激活订阅
    pub subscription: Option<&'a Subscription>,
}

#[derive(Debug)]
pub struct MergeOutput {
    pub config: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct MergeError {
    pub message: String,
}

fn kv(m: &mut Mapping, k: &str, v: impl Into<Value>) {
    m.insert(Value::String(k.to_string()), v.into());
}

fn str_seq<I: IntoIterator<Item = S>, S: Into<String>>(items: I) -> Value {
    Value::Sequence(items.into_iter().map(|s| Value::String(s.into())).collect())
}

fn needs_no_resolve(rule_type: &str) -> bool {
    matches!(rule_type.trim(), "IP-CIDR" | "IP-CIDR6" | "SRC-IP-CIDR")
}

/// 注入自动组「🚀 节点选择」（组员=全部节点名）。组名已存在时跳过（保留自定义同名组）。
fn inject_auto_group(
    groups: &mut Vec<Value>,
    group_names: &mut Vec<String>,
    node_names: &[String],
    warnings: &mut Vec<String>,
    reason: &str,
) {
    if group_names.iter().any(|n| n == AUTO_GROUP_NAME) {
        return;
    }
    warnings.push(format!("{reason}，已注入自动组「{AUTO_GROUP_NAME}」"));
    let mut m = Mapping::new();
    kv(&mut m, "name", AUTO_GROUP_NAME);
    kv(&mut m, "type", "select");
    kv(&mut m, "proxies", str_seq(node_names.iter().cloned()));
    groups.push(Value::Mapping(m));
    group_names.push(AUTO_GROUP_NAME.to_string());
}

/// 值是否为「空层级占位」（Null 或递归全为 Null 的 Mapping）。
/// 用于跳过 cover.yaml 模板中仅保留层级但真实值全被注释的区块，避免覆写或污染已有配置。
fn is_effectively_empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Mapping(m) => m.values().all(is_effectively_empty),
        _ => false,
    }
}

/// 递归剔除 Mapping 中所有空层级占位（Null / 全 Null 子映射），仅保留真实配置值。
fn prune_empty_nulls(v: Value) -> Value {
    match v {
        Value::Mapping(m) => {
            let mut out = Mapping::new();
            for (k, val) in m {
                if !is_effectively_empty(&val) {
                    out.insert(k, prune_empty_nulls(val));
                }
            }
            Value::Mapping(out)
        }
        other => other,
    }
}

/// 将 cover 映射深度合并到 base（cover 优先级最高）：
/// - 空层级占位（Null / 全 Null 子映射）直接跳过，不清空也不注入 null 键；
/// - 双方均为 Mapping 时递归合并（保留 base 中未在 cover 出现的兄弟键）；
/// - 标量、数组（含显式 `[]`）或类型不同时直接以 cover 覆写。
fn deep_merge_mapping(base: &mut Mapping, cover: Mapping) {
    for (k, cv) in cover {
        if is_effectively_empty(&cv) {
            continue;
        }
        match (base.get_mut(&k), cv) {
            (Some(Value::Mapping(base_sub)), Value::Mapping(cover_sub)) => {
                deep_merge_mapping(base_sub, cover_sub);
            }
            (_, cv) => {
                base.insert(k, prune_empty_nulls(cv));
            }
        }
    }
}

/// 解析并应用 cover.yaml 到已组装好的顶层 Mapping（最高优先级）。
fn apply_cover_yaml(root: &mut Mapping, cover_yaml: &str) -> Result<(), MergeError> {
    let val: Value = serde_yaml::from_str(cover_yaml).map_err(|e| MergeError {
        message: format!("cover.yaml 解析失败: {e}"),
    })?;
    match val {
        Value::Null => Ok(()),
        Value::Mapping(cover_map) => {
            deep_merge_mapping(root, cover_map);
            Ok(())
        }
        _ => Err(MergeError {
            message: "cover.yaml 顶层必须是 YAML 映射（key: value）".into(),
        }),
    }
}

/// 组装 config.yaml（不含 cover.yaml）。
/// 顶层键顺序：网络段 → profile → proxy-groups → rules → proxies。
/// 订阅组原样透传（不再去重/剔除失效成员/循环检测，订阅侧问题由 mihomo -t 预校验兜底）。
pub fn merge(ctx: MergeContext) -> Result<MergeOutput, MergeError> {
    merge_with_cover(ctx, None)
}

/// 组装 config.yaml，并在最后一步以最高优先级深度合并可选的 cover.yaml。
pub fn merge_with_cover(
    ctx: MergeContext,
    cover_yaml: Option<&str>,
) -> Result<MergeOutput, MergeError> {
    let mut warnings: Vec<String> = Vec::new();

    // ---------- 1. 订阅节点（重名去重：保留首个） ----------
    let mut nodes: Vec<Value> = Vec::new();
    let mut node_names: Vec<String> = Vec::new();
    if let Some(cache) = ctx.subscription.and_then(|s| s.cache.as_ref()) {
        for p in &cache.proxies {
            if node_names.contains(&p.name) {
                warnings.push(format!("订阅节点重名：「{}」重复，保留第一个", p.name));
                continue;
            }
            node_names.push(p.name.clone());
            nodes.push(p.yaml.clone());
        }
    }

    // ---------- 2. 订阅组原样透传（保序、保字段，不做任何过滤/校验） ----------
    let mut groups: Vec<Value> = Vec::new();
    let mut group_names: Vec<String> = Vec::new();
    if let Some(cache) = ctx.subscription.and_then(|s| s.cache.as_ref()) {
        for g in &cache.proxy_groups {
            let Some(m) = g.as_mapping() else { continue };
            let Some(name) = m.get(Value::String("name".into())).and_then(|v| v.as_str()) else {
                continue;
            };
            group_names.push(name.to_string());
            groups.push(Value::Mapping(m.clone()));
        }
    }

    // ---------- 3. 兜底自动组：有节点但无任何组 ----------
    if !nodes.is_empty() && groups.is_empty() {
        inject_auto_group(
            &mut groups,
            &mut group_names,
            &node_names,
            &mut warnings,
            "订阅有节点但无任何组",
        );
    }

    // ---------- 4. 引用校验目标集 ----------
    let mut targets: Vec<String> = node_names.clone();
    targets.extend(group_names.iter().cloned());
    targets.extend(BUILTIN_TARGETS.iter().map(|s| s.to_string()));

    // ---------- 5. 自定义规则（target 校验 → MergeError） ----------
    let mut rules: Vec<String> = Vec::new();
    for r in &ctx.overrides.rules {
        let target_trim = r.target.trim();
        let payload_trim = r.payload.trim();
        let rule_type_trim = r.rule_type.trim();
        let s = if rule_type_trim == "MATCH" {
            format!("MATCH,{target_trim}")
        } else if needs_no_resolve(rule_type_trim) {
            format!("{rule_type_trim},{payload_trim},{target_trim},no-resolve")
        } else {
            format!("{rule_type_trim},{payload_trim},{target_trim}")
        };
        // targets 比较时 trim，兼容用户输入带空格
        if !targets.iter().any(|t| t.trim() == target_trim) {
            return Err(MergeError {
                message: format!(
                    "自定义规则「{s}」的目标「{target_trim}」不存在（可用：订阅节点/组/内置 {}）",
                    BUILTIN_TARGETS.join("/")
                ),
            });
        }
        rules.push(s);
    }

    // ---------- 6. 订阅规则（去重 + 目标校验，丢弃记 warning） ----------
    if let Some(cache) = ctx.subscription.and_then(|s| s.cache.as_ref()) {
        for r in &cache.rules {
            // 去重：规范化后比较（去除逗号周围空格），兼容订阅中同一规则带空格的重复
            let normalized_dup = r
                .trim()
                .split(',')
                .map(|s| s.trim())
                .collect::<Vec<_>>()
                .join(",");
            if rules.contains(&normalized_dup) {
                warnings.push(format!("订阅规则「{r}」与已有规则重复，已丢弃"));
                continue;
            }
            // 目标解析：健壮处理前后空格、逻辑规则（AND/OR 含嵌套逗号）与 no-resolve 选项。
            // mihomo 规则格式 TYPE,payload,target[,选项...]；逻辑规则 payload 含逗号，故目标应取最后一段
            // （若最后一段为 no-resolve 则取倒数第二段）。MATCH 类无 payload，目标同样为最后一段。
            let trimmed = r.trim();
            if trimmed.is_empty() {
                warnings.push(format!("订阅规则「{r}」格式异常，已丢弃"));
                continue;
            }
            let parts: Vec<&str> = trimmed.split(',').map(|s| s.trim()).collect();
            // 判断是否为 no-resolve 选项（大小写不敏感）
            let is_no_resolve = parts
                .last()
                .map(|s| s.eq_ignore_ascii_case("no-resolve"))
                .unwrap_or(false);
            // 根据是否含 no-resolve 确定 target 位置与最小长度校验
            let target_raw: &str = if is_no_resolve {
                if parts.len() < 2 {
                    warnings.push(format!("订阅规则「{r}」格式异常，已丢弃"));
                    continue;
                }
                parts[parts.len() - 2]
            } else {
                // parts 非空（trimmed 非空保证至少 1 段）
                parts.last().copied().unwrap()
            };
            let target = target_raw.trim();
            if target.is_empty() {
                warnings.push(format!("订阅规则「{r}」格式异常，已丢弃"));
                continue;
            }
            // 长度校验：MATCH 需 >=2 段（no-resolve 时 >=3），非 MATCH 需 >=3 段（no-resolve 时 >=4）
            let is_match = parts
                .first()
                .map(|s| s.eq_ignore_ascii_case("MATCH"))
                .unwrap_or(false);
            let min_len = if is_match {
                if is_no_resolve {
                    3
                } else {
                    2
                }
            } else if is_no_resolve {
                4
            } else {
                3
            };
            if parts.len() < min_len {
                warnings.push(format!("订阅规则「{r}」格式异常，已丢弃"));
                continue;
            }
            // targets 来自订阅组名/节点名（YAML 解析已去引号与外层空格），此处对 target trim 后比较；
            // 为容错对 targets 元素也 trim 后比较。
            let target_exists = targets.iter().any(|t| t.trim() == target);
            if !target_exists {
                warnings.push(format!(
                    "订阅规则「{r}」的目标「{target}」不存在，已丢弃该规则"
                ));
                continue;
            }
            // 规范化存储：去除逗号周围多余空格，避免 mihomo 运行时因 "Proxy " 尾空格导致匹配失败
            let normalized = parts.join(",");
            rules.push(normalized);
        }
    }

    // ---------- 6b. 规则重排：MATCH 类规则固定置底（避免自定义 MATCH 在前遮蔽订阅规则） ----------
    // mihomo 语义要求 MATCH 恒为最后一条，否则后续规则不可达；此处对全部规则稳定分区。
    // 大小写不敏感：兼容机场不规范的 match/Match
    let has_match = rules.iter().any(|r| {
        r.trim()
            .split(',')
            .next()
            .map(|s| s.trim().eq_ignore_ascii_case("MATCH"))
            .unwrap_or(false)
    });
    if has_match {
        let (mut non_match, mut is_match): (Vec<String>, Vec<String>) =
            rules.into_iter().partition(|r| {
                !r.trim()
                    .split(',')
                    .next()
                    .map(|s| s.trim().eq_ignore_ascii_case("MATCH"))
                    .unwrap_or(false)
            });
        non_match.append(&mut is_match);
        rules = non_match;
    }

    // ---------- 7. 兜底默认规则：有节点但无任何规则 ----------
    if !nodes.is_empty() && rules.is_empty() {
        inject_auto_group(
            &mut groups,
            &mut group_names,
            &node_names,
            &mut warnings,
            "订阅无规则，默认规则模板引用自动组",
        );
        warnings.push("订阅无规则，已注入默认规则模板".into());
        rules.extend(DEFAULT_RULES.iter().map(|s| s.to_string()));
    }

    // ---------- 8. 组装（serde_yaml::Mapping 保序） ----------
    let s = ctx.settings;
    let mut root = Mapping::new();
    kv(&mut root, "port", s.port);
    kv(&mut root, "socks-port", s.socks_port);
    kv(&mut root, "mixed-port", s.mixed_port);
    kv(&mut root, "allow-lan", s.allow_lan);
    kv(&mut root, "mode", s.mode.clone());
    kv(&mut root, "ipv6", s.ipv6);
    kv(&mut root, "log-level", s.log_level.clone());
    kv(
        &mut root,
        "external-controller",
        s.external_controller.clone(),
    );
    kv(&mut root, "secret", s.secret.clone());
    let mut tun = Mapping::new();
    kv(&mut tun, "enable", s.tun.enable);
    kv(&mut tun, "stack", s.tun.stack.clone());
    kv(&mut tun, "auto-route", s.tun.auto_route);
    if let Some(v) = s.tun.auto_redirect {
        kv(&mut tun, "auto-redirect", v);
    }
    if let Some(v) = s.tun.auto_detect_interface {
        kv(&mut tun, "auto-detect-interface", v);
    }
    let route_exclude_address: Vec<String> = s
        .tun
        .route_exclude_address
        .iter()
        .filter_map(|a| {
            let trimmed = a.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        })
        .collect();
    if !route_exclude_address.is_empty() {
        kv(
            &mut tun,
            "route-exclude-address",
            str_seq(route_exclude_address),
        );
    }
    kv(
        &mut tun,
        "dns-hijack",
        str_seq(s.tun.dns_hijack.iter().cloned()),
    );
    kv(&mut tun, "mtu", s.tun.mtu);
    kv(&mut root, "tun", Value::Mapping(tun));
    let mut dns = Mapping::new();
    kv(&mut dns, "enable", s.dns.enable);
    kv(&mut dns, "listen", s.dns.listen.clone());
    kv(&mut dns, "enhanced-mode", s.dns.enhanced_mode.clone());
    kv(&mut dns, "fake-ip-range", s.dns.fake_ip_range.clone());
    kv(
        &mut dns,
        "nameserver",
        str_seq(s.dns.nameserver.iter().cloned()),
    );
    kv(
        &mut dns,
        "default-nameserver",
        str_seq(s.dns.default_nameserver.iter().cloned()),
    );
    kv(
        &mut dns,
        "fallback",
        str_seq(s.dns.fallback.iter().cloned()),
    );
    kv(
        &mut dns,
        "fake-ip-filter",
        str_seq(s.dns.fake_ip_filter.iter().cloned()),
    );
    kv(&mut root, "dns", Value::Mapping(dns));
    // 域名嗅探：TUN 流量通过 TLS SNI / HTTP Host 还原真实域名，使 DOMAIN(/KEYWORD/-SUFFIX) 规则生效
    // 否则 TUN 下 host 为空，仅 IP 类规则（GEOIP/IP-CIDR）生效，全部回落到 MATCH（🐟 漏网之鱼）
    let mut sniffer = Mapping::new();
    kv(&mut sniffer, "enable", true);
    kv(&mut sniffer, "force-dns-mapping", true);
    kv(&mut sniffer, "parse-pure-ip", true);
    let mut sniff = Mapping::new();
    let mut http = Mapping::new();
    kv(
        &mut http,
        "ports",
        Value::Sequence(vec![
            Value::Number(80.into()),
            Value::String("8080-8880".into()),
        ]),
    );
    kv(&mut http, "override-destination", true);
    let mut tls = Mapping::new();
    kv(
        &mut tls,
        "ports",
        Value::Sequence(vec![Value::Number(443.into()), Value::Number(8443.into())]),
    );
    kv(&mut tls, "override-destination", true);
    kv(&mut sniff, "HTTP", Value::Mapping(http));
    kv(&mut sniff, "TLS", Value::Mapping(tls));
    kv(&mut sniffer, "sniff", Value::Mapping(sniff));
    kv(&mut root, "sniffer", Value::Mapping(sniffer));
    // select 组选择持久化：重启后保持运行时切换的节点
    let mut profile = Mapping::new();
    kv(&mut profile, "store-selected", true);
    kv(&mut root, "profile", Value::Mapping(profile));

    if !groups.is_empty() {
        kv(&mut root, "proxy-groups", Value::Sequence(groups));
    }
    if !rules.is_empty() {
        kv(&mut root, "rules", str_seq(rules));
    }
    if !nodes.is_empty() {
        kv(&mut root, "proxies", Value::Sequence(nodes));
    }

    // ---------- 9. 最终覆盖：cover.yaml（最高优先级深度合并） ----------
    if let Some(raw) = cover_yaml {
        apply_cover_yaml(&mut root, raw)?;
    }

    let config = serde_yaml::to_string(&Value::Mapping(root)).map_err(|e| MergeError {
        message: format!("YAML 序列化失败: {e}"),
    })?;
    Ok(MergeOutput { config, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::models::{
        Overrides, ProxyNode, RunMode, Subscription, SubscriptionCache, TunSettings, UserRule,
    };
    use serde_yaml::{Mapping, Value};

    fn node(name: &str) -> ProxyNode {
        let mut m = Mapping::new();
        m.insert(Value::String("name".into()), Value::String(name.into()));
        m.insert(Value::String("type".into()), Value::String("ss".into()));
        m.insert(
            Value::String("server".into()),
            Value::String("1.2.3.4".into()),
        );
        m.insert(Value::String("port".into()), Value::Number(8388.into()));
        ProxyNode {
            name: name.into(),
            kind: "ss".into(),
            yaml: Value::Mapping(m),
        }
    }

    fn sub_group(name: &str, members: &[&str]) -> Value {
        let mut m = Mapping::new();
        m.insert(Value::String("name".into()), Value::String(name.into()));
        m.insert(Value::String("type".into()), Value::String("select".into()));
        m.insert(
            Value::String("proxies".into()),
            Value::Sequence(
                members
                    .iter()
                    .map(|s| Value::String(s.to_string()))
                    .collect(),
            ),
        );
        Value::Mapping(m)
    }

    fn sub(nodes: Vec<ProxyNode>, groups: Vec<Value>, rules: Vec<String>) -> Subscription {
        Subscription {
            name: "测试订阅".into(),
            url: "https://example.com/sub".into(),
            last_fetch: None,
            active: true,
            cache: Some(SubscriptionCache {
                proxies: nodes,
                proxy_groups: groups,
                rules,
                fetched_at: "t".into(),
            }),
        }
    }

    fn rule(rule_type: &str, payload: &str, target: &str) -> UserRule {
        UserRule {
            rule_type: rule_type.into(),
            payload: payload.into(),
            target: target.into(),
        }
    }

    fn do_merge(overrides: Overrides, sub: Option<Subscription>) -> MergeOutput {
        merge(MergeContext {
            settings: &NetworkSettings::default(),
            overrides: &overrides,
            subscription: sub.as_ref(),
        })
        .expect("merge 应成功")
    }

    fn do_merge_err(overrides: Overrides, sub: Option<Subscription>) -> MergeError {
        merge(MergeContext {
            settings: &NetworkSettings::default(),
            overrides: &overrides,
            subscription: sub.as_ref(),
        })
        .expect_err("merge 应失败")
    }

    fn parse_out(out: &MergeOutput) -> Value {
        serde_yaml::from_str(&out.config).expect("输出应为合法 yaml")
    }

    fn top_keys(v: &Value) -> Vec<String> {
        v.as_mapping()
            .unwrap()
            .keys()
            .map(|k| k.as_str().unwrap().to_string())
            .collect()
    }

    // ---- 1. 完整合并 ----

    #[test]
    fn full_merge() {
        let mut o = Overrides::default();
        o.rules.push(rule("DOMAIN-SUFFIX", "example.com", "订阅组"));
        let s = sub(
            vec![node("节点1"), node("节点2")],
            vec![
                sub_group("订阅组", &["节点2"]),
                sub_group("订阅组2", &["节点1", "节点2"]),
            ],
            vec!["DOMAIN,test.com,订阅组".into(), "MATCH,订阅组".into()],
        );
        let out = do_merge(o, Some(s));
        assert!(out.warnings.is_empty(), "警告: {:?}", out.warnings);

        let v = parse_out(&out);
        // 顶层键顺序
        let keys = top_keys(&v);
        let want = [
            "port",
            "socks-port",
            "mixed-port",
            "allow-lan",
            "mode",
            "ipv6",
            "log-level",
            "external-controller",
            "secret",
            "tun",
            "dns",
            "sniffer",
            "profile",
            "proxy-groups",
            "rules",
            "proxies",
        ];
        assert_eq!(keys, want, "顶层键顺序");

        // 网络段字段
        assert_eq!(v["port"], Value::Number(7890.into()));
        assert_eq!(v["mode"], Value::String("rule".into()));
        assert_eq!(v["tun"]["stack"], Value::String("mixed".into()));
        // tun 新增字段：三态，默认不配置（None→不写键，由 mihomo 自行决定）
        assert_eq!(v["tun"]["auto-route"], Value::Bool(true));
        let tun_map = v["tun"].as_mapping().unwrap();
        assert!(
            !tun_map.contains_key(Value::String("auto-redirect".into())),
            "默认不含 auto-redirect"
        );
        assert!(
            !tun_map.contains_key(Value::String("auto-detect-interface".into())),
            "默认不含 auto-detect-interface"
        );
        // tun 键序（默认不含两键）：enable → stack → auto-route → dns-hijack → mtu
        let tun_keys: Vec<String> = tun_map
            .keys()
            .map(|k| k.as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            tun_keys,
            vec!["enable", "stack", "auto-route", "dns-hijack", "mtu"],
            "tun 键序"
        );
        assert_eq!(v["dns"]["enhanced-mode"], Value::String("fake-ip".into()));
        assert_eq!(
            v["dns"]["nameserver"][0],
            Value::String("https://doh.pub/dns-query".into())
        );
        assert_eq!(v["secret"].as_str().unwrap().len(), 32);

        // select 组选择持久化
        assert_eq!(v["profile"]["store-selected"], Value::Bool(true));

        // 组顺序：订阅组原样透传
        let gs = v["proxy-groups"].as_sequence().unwrap();
        assert_eq!(gs[0]["name"], Value::String("订阅组".into()));
        assert_eq!(gs[1]["name"], Value::String("订阅组2".into()));
        assert_eq!(gs[0]["type"], Value::String("select".into()));

        // 规则顺序：自定义规则在前
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(
            rs[0],
            Value::String("DOMAIN-SUFFIX,example.com,订阅组".into())
        );
        assert_eq!(rs[1], Value::String("DOMAIN,test.com,订阅组".into()));
        assert_eq!(rs[2], Value::String("MATCH,订阅组".into()));

        // 节点
        let ps = v["proxies"].as_sequence().unwrap();
        assert_eq!(ps.len(), 2);
        assert_eq!(ps[0]["name"], Value::String("节点1".into()));
        assert_eq!(ps[1]["name"], Value::String("节点2".into()));
    }

    // ---- 2. 订阅内 proxies 重名 → 保留首个 ----

    #[test]
    fn duplicate_subscription_proxies_keep_first() {
        let s = sub(
            vec![node("a"), node("a"), node("b")],
            vec![sub_group("g", &["a", "b"])],
            vec![],
        );
        let out = do_merge(Overrides::default(), Some(s));
        let v = parse_out(&out);
        let ps = v["proxies"].as_sequence().unwrap();
        assert_eq!(ps.len(), 2);
        assert_eq!(ps[0]["name"], Value::String("a".into()));
        assert_eq!(ps[1]["name"], Value::String("b".into()));
        assert!(
            out.warnings.iter().any(|w| w.contains("a")),
            "警告应提及重名节点: {:?}",
            out.warnings
        );
    }

    // ---- 4. 订阅组名与节点名冲突 → 原样透传（不再丢弃） ----

    #[test]
    fn sub_group_name_same_as_node_passthrough() {
        let s = sub(
            vec![node("冲突节点")],
            vec![
                sub_group("冲突节点", &[]),
                sub_group("正常组", &["冲突节点"]),
            ],
            vec!["MATCH,正常组".into()],
        );
        let out = do_merge(Overrides::default(), Some(s));
        assert!(out.warnings.is_empty(), "警告: {:?}", out.warnings);
        let v = parse_out(&out);
        let gs = v["proxy-groups"].as_sequence().unwrap();
        assert_eq!(gs.len(), 2, "重名组原样透传: {gs:?}");
        assert_eq!(gs[0]["name"], Value::String("冲突节点".into()));
        assert_eq!(gs[1]["name"], Value::String("正常组".into()));
    }

    // ---- 5. 自定义规则 target 缺失 → MergeError ----

    #[test]
    fn custom_rule_bad_target_is_error() {
        let mut o = Overrides::default();
        o.rules.push(rule("DOMAIN", "x.com", "不存在的目标"));
        let e = do_merge_err(o, None);
        assert!(
            e.message.contains("DOMAIN,x.com,不存在的目标") && e.message.contains("不存在的目标"),
            "错误信息应含规则与缺失目标: {}",
            e.message
        );
    }

    // ---- 6. 自定义组成员缺失 → MergeError（自定义组已废弃：仅保留自定义规则校验） ----

    // ---- 7. 兜底：仅节点无组无规则 → 自动组 + 默认规则 ----

    #[test]
    fn fallback_auto_group_and_default_rules() {
        let s = sub(vec![node("节点1"), node("节点2")], vec![], vec![]);
        let out = do_merge(Overrides::default(), Some(s));
        let v = parse_out(&out);
        let gs = v["proxy-groups"].as_sequence().unwrap();
        assert_eq!(gs.len(), 1);
        assert_eq!(gs[0]["name"], Value::String(AUTO_GROUP_NAME.into()));
        let members = gs[0]["proxies"].as_sequence().unwrap();
        assert_eq!(members.len(), 2);
        assert_eq!(members[0], Value::String("节点1".into()));
        assert_eq!(members[1], Value::String("节点2".into()));
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(
            rs.iter()
                .map(|r| r.as_str().unwrap().to_string())
                .collect::<Vec<_>>(),
            DEFAULT_RULES.to_vec()
        );
        assert!(
            out.warnings.len() >= 2,
            "应有自动组+默认规则两条警告: {:?}",
            out.warnings
        );
    }

    // ---- 8. 无激活订阅 → 仅网络 + 自定义规则（无组） ----

    #[test]
    fn no_subscription_no_proxies_no_template() {
        let mut o = Overrides::default();
        o.rules.push(rule("MATCH", "", "DIRECT"));
        let out = do_merge(o, None);
        assert!(out.warnings.is_empty(), "警告: {:?}", out.warnings);
        let v = parse_out(&out);
        let keys = top_keys(&v);
        assert!(
            !keys.contains(&"proxy-groups".to_string()),
            "不应有 proxy-groups 键: {keys:?}"
        );
        assert!(
            !keys.contains(&"proxies".to_string()),
            "不应有 proxies 键: {keys:?}"
        );
        assert!(keys.len() <= 14, "不应注入模板: {keys:?}");
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(rs[0], Value::String("MATCH,DIRECT".into()));
    }

    // ---- 10. 订阅组成员不存在 → 原样透传（不再剔除） ----

    #[test]
    fn sub_group_missing_members_passthrough() {
        let s = sub(
            vec![node("节点1")],
            vec![
                sub_group("好组", &["节点1", "幽灵"]),
                sub_group("全坏组", &["幽灵1", "幽灵2"]),
            ],
            vec!["MATCH,好组".into()],
        );
        let out = do_merge(Overrides::default(), Some(s));
        assert!(out.warnings.is_empty(), "警告: {:?}", out.warnings);
        let v = parse_out(&out);
        let gs = v["proxy-groups"].as_sequence().unwrap();
        assert_eq!(gs.len(), 2, "全部组原样透传: {gs:?}");
        assert_eq!(gs[0]["name"], Value::String("好组".into()));
        assert_eq!(gs[1]["name"], Value::String("全坏组".into()));
        let members = gs[0]["proxies"].as_sequence().unwrap();
        assert_eq!(members.len(), 2, "幽灵成员原样保留");
        assert_eq!(members[0], Value::String("节点1".into()));
        assert_eq!(members[1], Value::String("幽灵".into()));
    }

    // ---- 11. 内置 target 合法 ----

    #[test]
    fn builtin_targets_are_valid() {
        let mut o = Overrides::default();
        for t in BUILTIN_TARGETS {
            o.rules.push(rule("MATCH", "", t));
        }
        let s = sub(vec![node("节点1")], vec![], vec![]);
        let out = do_merge(o, Some(s));
        let v = parse_out(&out);
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(rs.len(), BUILTIN_TARGETS.len());
        // 兜底默认规则不应注入（已有自定义规则）
        assert_eq!(
            rs[0],
            Value::String(format!("MATCH,{}", BUILTIN_TARGETS[0]))
        );
    }

    // ---- 12. MATCH 规则序列化无 payload ----

    #[test]
    fn match_rule_serialization() {
        let mut o = Overrides::default();
        o.rules.push(UserRule {
            rule_type: "MATCH".into(),
            payload: "".into(),
            target: "节点1".into(),
        });
        let s = sub(vec![node("节点1")], vec![], vec![]);
        let out = do_merge(o, Some(s));
        let v = parse_out(&out);
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(rs[0], Value::String("MATCH,节点1".into()));
    }

    // ---- 13. GEOIP 规则 ----

    #[test]
    fn geoip_rule_serialization() {
        let mut o = Overrides::default();
        o.rules.push(rule("GEOIP", "CN", "DIRECT"));
        let s = sub(vec![node("节点1")], vec![], vec![]);
        let out = do_merge(o, Some(s));
        let v = parse_out(&out);
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(rs[0], Value::String("GEOIP,CN,DIRECT".into()));
    }

    // ---- 补充：订阅有节点但无规则 → 兜底默认规则需先注入自动组（无悬空引用） ----

    #[test]
    fn default_rules_with_custom_groups_injects_auto_group() {
        let s = sub(vec![node("节点1"), node("节点2")], vec![], vec![]);
        let out = do_merge(Overrides::default(), Some(s));
        let v = parse_out(&out);
        // 默认规则注入且自动组存在 → 无悬空引用
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(
            rs.iter()
                .map(|r| r.as_str().unwrap().to_string())
                .collect::<Vec<_>>(),
            DEFAULT_RULES.to_vec()
        );
        let gs = v["proxy-groups"].as_sequence().unwrap();
        let names: Vec<&str> = gs.iter().map(|g| g["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec![AUTO_GROUP_NAME], "自动组: {names:?}");
        // 自动组成员 = 全部节点
        let auto = gs
            .iter()
            .find(|g| g["name"].as_str() == Some(AUTO_GROUP_NAME))
            .unwrap();
        assert_eq!(auto["proxies"].as_sequence().unwrap().len(), 2);
        assert!(
            out.warnings.iter().any(|w| w.contains("已注入自动组")),
            "应警告注入自动组: {:?}",
            out.warnings
        );
    }

    // ---- 补充：订阅规则去重（与自定义规则重复） ----

    #[test]
    fn duplicate_sub_rules_dropped() {
        let mut o = Overrides::default();
        o.rules.push(rule("DOMAIN", "x.com", "节点1"));
        let s = sub(
            vec![node("节点1")],
            vec![],
            vec![
                "DOMAIN,x.com,节点1".into(),
                "DOMAIN,x.com,节点1".into(),
                "DOMAIN,y.com,节点1".into(),
            ],
        );
        let out = do_merge(o, Some(s));
        let v = parse_out(&out);
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(rs.len(), 2);
        assert_eq!(rs[0], Value::String("DOMAIN,x.com,节点1".into()));
        assert_eq!(rs[1], Value::String("DOMAIN,y.com,节点1".into()));
    }

    // ---- 补充：订阅缓存缺失视为无内容 ----

    #[test]
    fn subscription_without_cache_is_empty() {
        let s = Subscription {
            name: "无缓存".into(),
            url: "https://x".into(),
            last_fetch: None,
            active: true,
            cache: None,
        };
        let out = do_merge(Overrides::default(), Some(s));
        let v = parse_out(&out);
        let keys = top_keys(&v);
        assert!(!keys.contains(&"proxies".to_string()));
    }

    // ---- 补充：订阅组含内置保留名成员（DIRECT/REJECT）→ 保留且不警告 ----

    #[test]
    fn sub_group_builtin_members_kept() {
        let s = sub(
            vec![node("节点1")],
            vec![sub_group("🔰 选择节点", &["DIRECT", "REJECT", "节点1"])],
            vec!["MATCH,🔰 选择节点".into()],
        );
        let out = do_merge(Overrides::default(), Some(s));
        assert!(out.warnings.is_empty(), "警告: {:?}", out.warnings);
        let v = parse_out(&out);
        let gs = v["proxy-groups"].as_sequence().unwrap();
        assert_eq!(gs.len(), 1);
        assert_eq!(gs[0]["name"], Value::String("🔰 选择节点".into()));
        let members: Vec<String> = gs[0]["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|m| m.as_str().unwrap().to_string())
            .collect();
        assert_eq!(members, vec!["DIRECT", "REJECT", "节点1"], "成员顺序不变");
    }

    // ---- 补充：订阅组仅含内置名成员 → 组保留（回归保护 kept.is_empty→丢组 路径） ----

    #[test]
    fn sub_group_only_builtin_members_survives() {
        let s = sub(
            vec![node("节点1")], // 有节点但组不引用它（组只含 DIRECT 是合法配置）
            vec![sub_group("仅内置组", &["DIRECT"])],
            vec!["MATCH,仅内置组".into()],
        );
        let out = do_merge(Overrides::default(), Some(s));
        let v = parse_out(&out);
        let gs = v["proxy-groups"].as_sequence().unwrap();
        assert_eq!(gs.len(), 1, "组不应被丢弃: {gs:?}");
        assert_eq!(gs[0]["name"], Value::String("仅内置组".into()));
        let members = gs[0]["proxies"].as_sequence().unwrap();
        assert_eq!(members.len(), 1);
        assert_eq!(members[0], Value::String("DIRECT".into()));
    }

    // ---- 订阅组链式引用 ----

    // 1. 订阅组链式引用（A 引用 B）→ 保留无警告
    #[test]
    fn sub_group_chain_reference_kept() {
        let s = sub(
            vec![node("节点1")],
            vec![sub_group("A组", &["B组"]), sub_group("B组", &["节点1"])],
            vec!["MATCH,A组".into()],
        );
        let out = do_merge(Overrides::default(), Some(s));
        assert!(out.warnings.is_empty(), "警告: {:?}", out.warnings);
        let v = parse_out(&out);
        let gs = v["proxy-groups"].as_sequence().unwrap();
        assert_eq!(gs.len(), 2);
        assert_eq!(gs[0]["name"], Value::String("A组".into()));
        assert_eq!(gs[1]["name"], Value::String("B组".into()));
        let members: Vec<String> = gs[0]["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|m| m.as_str().unwrap().to_string())
            .collect();
        assert_eq!(members, vec!["B组"], "A 组引用 B 组应保留");
    }

    // ---- 补充：订阅规则带 no-resolve 选项（IP-CIDR,payload,组,no-resolve）→
    // 目标解析取第 3 段（payload 之后），规则原样保留 ----------------

    #[test]
    fn sub_rule_with_no_resolve_option_kept() {
        let s = sub(
            vec![node("节点1")],
            vec![sub_group("组A", &["节点1"])],
            vec!["IP-CIDR,0.0.0.0/8,组A,no-resolve".into()],
        );
        let out = do_merge(Overrides::default(), Some(s));
        assert!(out.warnings.is_empty(), "警告: {:?}", out.warnings);
        let v = parse_out(&out);
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(
            rs[0],
            Value::String("IP-CIDR,0.0.0.0/8,组A,no-resolve".into()),
            "规则应原样保留（含 no-resolve 选项），不被误当目标"
        );
    }

    // ---- 补充：MATCH 类规则（无 payload）目标在第 2 段 → 保留 ----

    #[test]
    fn sub_rule_match_target_is_second_segment() {
        let s = sub(
            vec![node("节点1")],
            vec![sub_group("组A", &["节点1"])],
            vec!["MATCH,组A".into()],
        );
        let out = do_merge(Overrides::default(), Some(s));
        assert!(out.warnings.is_empty(), "警告: {:?}", out.warnings);
        let v = parse_out(&out);
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(rs[0], Value::String("MATCH,组A".into()));
    }

    // ---- 补充：带 no-resolve 的规则目标确实不存在 → 仍丢弃（选项不影响校验） ----

    #[test]
    fn sub_rule_no_resolve_with_missing_target_dropped() {
        let s = sub(
            vec![node("节点1")],
            vec![sub_group("组A", &["节点1"])],
            vec![
                "IP-CIDR,8.8.8.8/32,不存在组,no-resolve".into(),
                "MATCH,组A".into(),
            ],
        );
        let out = do_merge(Overrides::default(), Some(s));
        let v = parse_out(&out);
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(rs.len(), 1, "不存在组的规则应被丢弃: {rs:?}");
        assert_eq!(rs[0], Value::String("MATCH,组A".into()));
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("IP-CIDR,8.8.8.8/32,不存在组,no-resolve")
                    && w.contains("已丢弃")),
            "应警告丢弃: {:?}",
            out.warnings
        );
    }

    // ---- 补充：格式异常的订阅规则（段数不足）→ 丢弃 + 格式异常 warning ----

    #[test]
    fn malformed_sub_rule_dropped_with_format_warning() {
        let s = sub(
            vec![node("节点1")],
            vec![sub_group("组A", &["节点1"])],
            vec!["FOO,BAR".into(), "MATCH,组A".into()],
        );
        let out = do_merge(Overrides::default(), Some(s));
        let v = parse_out(&out);
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(rs.len(), 1, "格式异常的规则应被丢弃: {rs:?}");
        assert_eq!(rs[0], Value::String("MATCH,组A".into()));
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("FOO,BAR") && w.contains("格式异常")),
            "应警告格式异常: {:?}",
            out.warnings
        );
    }

    // ---- 补充：settings 非默认值（mode/ipv6/tun.enable）写入 config.yaml ----
    // 仪表盘热切开关双写 settings.toml 后，merge 必须把持久化值带进 config.yaml，
    // 结构性变更（订阅更新/切换 → 重启）后开关状态不丢失。

    #[test]
    fn settings_mode_ipv6_tun_written_to_config() {
        let s = NetworkSettings {
            mode: "global".into(),
            ipv6: true,
            tun: TunSettings {
                enable: true,
                ..Default::default()
            },
            run_mode: RunMode::Systemd,
            ..Default::default()
        };
        let out = merge(MergeContext {
            settings: &s,
            overrides: &Overrides::default(),
            subscription: None,
        })
        .expect("merge 应成功");
        let v = parse_out(&out);
        assert_eq!(v["mode"], Value::String("global".into()));
        assert_eq!(v["ipv6"], Value::Bool(true));
        assert_eq!(v["tun"]["enable"], Value::Bool(true));
    }

    // ---- 补充：订阅组原样透传（重名/空成员/幽灵成员/循环均不干预） ----

    #[test]
    fn subscription_groups_passthrough_verbatim() {
        let s = sub(
            vec![node("节点1"), node("节点2")],
            vec![
                sub_group("重名组", &["节点1"]),
                sub_group("重名组", &["节点2"]), // 重名保留（mihomo -t 兜底）
                sub_group("空组", &[]),          // 空组保留
                sub_group("幽灵组", &["不存在"]), // 失效成员保留
            ],
            vec!["MATCH,幽灵组".into()],
        );
        let out = do_merge(Overrides::default(), Some(s));
        assert!(
            out.warnings.is_empty(),
            "透传不应有警告: {:?}",
            out.warnings
        );
        let v = parse_out(&out);
        let gs = v["proxy-groups"].as_sequence().unwrap();
        assert_eq!(gs.len(), 4, "全部组原样保留: {gs:?}");
        assert_eq!(gs[0]["name"], Value::String("重名组".into()));
        assert_eq!(gs[1]["name"], Value::String("重名组".into()));
        assert_eq!(gs[2]["name"], Value::String("空组".into()));
        let members: Vec<String> = gs[3]["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|m| m.as_str().unwrap().to_string())
            .collect();
        assert_eq!(members, vec!["不存在"], "幽灵成员原样保留");
    }

    #[test]
    fn subscription_group_cycle_passthrough() {
        let s = sub(
            vec![node("节点1")],
            vec![sub_group("S1", &["S2"]), sub_group("S2", &["S1"])],
            vec![],
        );
        let out = do_merge(Overrides::default(), Some(s));
        let v = parse_out(&out);
        let gs = v["proxy-groups"].as_sequence().unwrap();
        assert_eq!(gs.len(), 3, "循环组透传 + 兜底自动组: {gs:?}");
        assert_eq!(gs[0]["name"], Value::String("S1".into()));
        assert_eq!(gs[1]["name"], Value::String("S2".into()));
    }

    #[test]
    fn profile_store_selected_written() {
        let s = sub(vec![node("节点1")], vec![], vec!["MATCH,节点1".into()]);
        let out = do_merge(Overrides::default(), Some(s));
        let v = parse_out(&out);
        assert_eq!(v["profile"]["store-selected"], Value::Bool(true));
    }

    #[test]
    fn tun_auto_redirect_and_detect_interface_written() {
        // 三态：默认 None→不写键（由 mihomo 自行决定，避免 LAN UDP 被劫持）
        let out = do_merge(Overrides::default(), None);
        let v = parse_out(&out);
        let tun_map = v["tun"].as_mapping().unwrap();
        assert!(!tun_map.contains_key(Value::String("auto-redirect".into())));
        assert!(!tun_map.contains_key(Value::String("auto-detect-interface".into())));
        let tun_keys: Vec<String> = tun_map
            .keys()
            .map(|k| k.as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            tun_keys,
            vec!["enable", "stack", "auto-route", "dns-hijack", "mtu"],
            "默认键序不含两键"
        );
        // 显式 Some(false) 时写入 false
        let s_false = NetworkSettings {
            tun: TunSettings {
                auto_redirect: Some(false),
                auto_detect_interface: Some(false),
                ..Default::default()
            },
            ..Default::default()
        };
        let out_false = merge(MergeContext {
            settings: &s_false,
            overrides: &Overrides::default(),
            subscription: None,
        })
        .expect("merge 应成功");
        let v_false: Value = serde_yaml::from_str(&out_false.config).unwrap();
        assert_eq!(v_false["tun"]["auto-redirect"], Value::Bool(false));
        assert_eq!(v_false["tun"]["auto-detect-interface"], Value::Bool(false));
        assert!(v_false["tun"]
            .as_mapping()
            .unwrap()
            .contains_key(Value::String("auto-redirect".into())));
        assert!(v_false["tun"]
            .as_mapping()
            .unwrap()
            .contains_key(Value::String("auto-detect-interface".into())));
        // 显式 Some(true) 时写入 true
        let s = NetworkSettings {
            tun: TunSettings {
                auto_redirect: Some(true),
                auto_detect_interface: Some(true),
                ..Default::default()
            },
            ..Default::default()
        };
        let out2 = merge(MergeContext {
            settings: &s,
            overrides: &Overrides::default(),
            subscription: None,
        })
        .expect("merge 应成功");
        let v2: Value = serde_yaml::from_str(&out2.config).unwrap();
        assert_eq!(v2["tun"]["auto-redirect"], Value::Bool(true));
        assert_eq!(v2["tun"]["auto-detect-interface"], Value::Bool(true));
        // 键序断言（显式写入时完整顺序）
        let tun_keys2: Vec<String> = v2["tun"]
            .as_mapping()
            .unwrap()
            .keys()
            .map(|k| k.as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            tun_keys2,
            vec![
                "enable",
                "stack",
                "auto-route",
                "auto-redirect",
                "auto-detect-interface",
                "dns-hijack",
                "mtu"
            ]
        );
        // 单个字段显式：仅该键出现，顺序仍保序
        let s_partial = NetworkSettings {
            tun: TunSettings {
                auto_redirect: Some(true),
                auto_detect_interface: None,
                ..Default::default()
            },
            ..Default::default()
        };
        let out_p = merge(MergeContext {
            settings: &s_partial,
            overrides: &Overrides::default(),
            subscription: None,
        })
        .expect("merge 应成功");
        let v_p: Value = serde_yaml::from_str(&out_p.config).unwrap();
        let m_p = v_p["tun"].as_mapping().unwrap();
        assert!(m_p.contains_key(Value::String("auto-redirect".into())));
        assert!(!m_p.contains_key(Value::String("auto-detect-interface".into())));
        assert_eq!(v_p["tun"]["auto-redirect"], Value::Bool(true));
    }

    #[test]
    fn tun_route_exclude_address_written_when_non_empty() {
        // 默认空数组：不写 route-exclude-address 键
        let out_default = do_merge(Overrides::default(), None);
        let v_default = parse_out(&out_default);
        let tun_default = v_default["tun"].as_mapping().unwrap();
        assert!(!tun_default.contains_key(Value::String("route-exclude-address".into())));

        // 全空白项同样视为未配置，不写键
        let s_blank = NetworkSettings {
            tun: TunSettings {
                route_exclude_address: vec!["".into(), "   ".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let out_blank = merge(MergeContext {
            settings: &s_blank,
            overrides: &Overrides::default(),
            subscription: None,
        })
        .expect("merge 应成功");
        let v_blank: Value = serde_yaml::from_str(&out_blank.config).unwrap();
        assert!(!v_blank["tun"]
            .as_mapping()
            .unwrap()
            .contains_key(Value::String("route-exclude-address".into())));

        // 非空 IPv4/IPv6 CIDR（含前后空白与空项）：trim 去空后按序写入
        let s = NetworkSettings {
            tun: TunSettings {
                auto_redirect: Some(true),
                auto_detect_interface: Some(true),
                route_exclude_address: vec![
                    " 192.168.0.0/16 ".into(),
                    "".into(),
                    "10.0.0.0/8".into(),
                    "fc00::/7".into(),
                ],
                ..Default::default()
            },
            ..Default::default()
        };
        let out = merge(MergeContext {
            settings: &s,
            overrides: &Overrides::default(),
            subscription: None,
        })
        .expect("merge 应成功");
        let v: Value = serde_yaml::from_str(&out.config).unwrap();
        assert_eq!(
            v["tun"]["route-exclude-address"],
            Value::Sequence(vec![
                Value::String("192.168.0.0/16".into()),
                Value::String("10.0.0.0/8".into()),
                Value::String("fc00::/7".into()),
            ])
        );
        let tun_keys: Vec<String> = v["tun"]
            .as_mapping()
            .unwrap()
            .keys()
            .map(|k| k.as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            tun_keys,
            vec![
                "enable",
                "stack",
                "auto-route",
                "auto-redirect",
                "auto-detect-interface",
                "route-exclude-address",
                "dns-hijack",
                "mtu"
            ]
        );
    }

    #[test]
    fn sub_group_url_test_extra_fields_passthrough() {
        // url-test 组带 url/interval/tolerance 等扩展字段：原样输出不丢字段
        let mut m = Mapping::new();
        m.insert(
            Value::String("name".into()),
            Value::String("自动选择".into()),
        );
        m.insert(
            Value::String("type".into()),
            Value::String("url-test".into()),
        );
        m.insert(
            Value::String("url".into()),
            Value::String("http://x/generate_204".into()),
        );
        m.insert(Value::String("interval".into()), Value::Number(120.into()));
        m.insert(Value::String("tolerance".into()), Value::Number(50.into()));
        m.insert(
            Value::String("proxies".into()),
            Value::Sequence(vec![Value::String("节点1".into())]),
        );
        let s = sub(
            vec![node("节点1")],
            vec![Value::Mapping(m)],
            vec!["MATCH,自动选择".into()],
        );
        let out = do_merge(Overrides::default(), Some(s));
        let v = parse_out(&out);
        let gs = v["proxy-groups"].as_sequence().unwrap();
        assert_eq!(gs.len(), 1);
        assert_eq!(gs[0]["url"], Value::String("http://x/generate_204".into()));
        assert_eq!(gs[0]["interval"], Value::Number(120.into()));
        assert_eq!(gs[0]["tolerance"], Value::Number(50.into()));
    }

    #[test]
    fn needs_no_resolve_types() {
        assert!(needs_no_resolve("IP-CIDR"));
        assert!(needs_no_resolve("IP-CIDR6"));
        assert!(needs_no_resolve("SRC-IP-CIDR"));
        assert!(needs_no_resolve(" IP-CIDR "));
        assert!(needs_no_resolve(" IP-CIDR6 "));
        assert!(!needs_no_resolve("GEOSITE"));
        assert!(!needs_no_resolve("GEOIP"));
        assert!(!needs_no_resolve("DOMAIN"));
        assert!(!needs_no_resolve("DOMAIN-SUFFIX"));
        assert!(!needs_no_resolve("MATCH"));
        assert!(!needs_no_resolve(""));
    }

    #[test]
    fn merge_custom_ip_cidr_has_no_resolve() {
        let mut o = Overrides::default();
        o.rules.push(rule("IP-CIDR", "192.168.0.0/16", "DIRECT"));
        let out = do_merge(o, None);
        let v = parse_out(&out);
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(rs.len(), 1);
        assert_eq!(
            rs[0],
            Value::String("IP-CIDR,192.168.0.0/16,DIRECT,no-resolve".into())
        );
    }

    #[test]
    fn merge_custom_ip_cidr6_has_no_resolve() {
        let mut o = Overrides::default();
        o.rules.push(rule("IP-CIDR6", "2001:db8::/32", "DIRECT"));
        let out = do_merge(o, None);
        let v = parse_out(&out);
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(rs.len(), 1);
        assert_eq!(
            rs[0],
            Value::String("IP-CIDR6,2001:db8::/32,DIRECT,no-resolve".into())
        );
    }

    #[test]
    fn merge_custom_src_ip_cidr_has_no_resolve() {
        let mut o = Overrides::default();
        o.rules.push(rule("SRC-IP-CIDR", "10.0.0.0/8", "DIRECT"));
        let out = do_merge(o, None);
        let v = parse_out(&out);
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(rs.len(), 1);
        assert_eq!(
            rs[0],
            Value::String("SRC-IP-CIDR,10.0.0.0/8,DIRECT,no-resolve".into())
        );
    }

    #[test]
    fn merge_custom_geosite_no_no_resolve() {
        let mut o = Overrides::default();
        o.rules.push(rule("GEOSITE", "google", "DIRECT"));
        let out = do_merge(o, None);
        let v = parse_out(&out);
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0], Value::String("GEOSITE,google,DIRECT".into()));
    }

    #[test]
    fn merge_custom_ip_cidr_with_whitespace_trims_and_appends_no_resolve() {
        let mut o = Overrides::default();
        o.rules
            .push(rule(" IP-CIDR ", " 192.168.0.0/16 ", " DIRECT "));
        let out = do_merge(o, None);
        let v = parse_out(&out);
        let rs = v["rules"].as_sequence().unwrap();
        assert_eq!(rs.len(), 1);
        assert_eq!(
            rs[0],
            Value::String("IP-CIDR,192.168.0.0/16,DIRECT,no-resolve".into())
        );
    }

    #[test]
    fn cover_template_is_valid_yaml_and_noop_on_merge() {
        let s = NetworkSettings::default();
        let o = Overrides::default();
        let base = merge(MergeContext {
            settings: &s,
            overrides: &o,
            subscription: None,
        })
        .expect("基础 merge 应成功");
        let with_tpl = merge_with_cover(
            MergeContext {
                settings: &s,
                overrides: &o,
                subscription: None,
            },
            Some(crate::core::settings::COVER_TEMPLATE),
        )
        .expect("默认 cover.yaml 模板合并应成功");
        assert_eq!(
            with_tpl.config, base.config,
            "未取消注释的 cover.yaml 模板不应改动任何生成结果"
        );
    }

    #[test]
    fn cover_yaml_deep_merges_with_highest_priority_and_prunes_nulls() {
        let s = NetworkSettings {
            mode: "rule".into(),
            tun: TunSettings {
                enable: false,
                mtu: 9000,
                ..TunSettings::default()
            },
            ..NetworkSettings::default()
        };
        let cover = r#"
mode: global
geodata-mode: true
tun:
  enable: true
  strict-route: true
  route-exclude-address:
    - 169.254.0.0/16
dns:
  fake-ip-filter:
    - "*.lan"
    - "+.local"
    - "+.argotunnel.com"
  fallback-filter:
    # geoip: true
  nameserver-policy:
    "+.corp.local": "10.0.0.53"
sniffer:
  sniff:
    HTTP:
      # ports: [80]
    QUIC:
      ports: [443]
ntp:
  enable: true
  server: time.apple.com
experimental:
  # quic-go-disable-gso: false
"#;
        let out = merge_with_cover(
            MergeContext {
                settings: &s,
                overrides: &Overrides::default(),
                subscription: None,
            },
            Some(cover),
        )
        .expect("cover 合并应成功");
        let v: Value = serde_yaml::from_str(&out.config).unwrap();

        // 最高优先级标量覆盖 + 新顶层键
        assert_eq!(v["mode"], Value::String("global".into()));
        assert_eq!(v["geodata-mode"], Value::Bool(true));

        // tun 深度合并：覆写 enable/新增 strict-route 与 route-exclude-address，同时保留原 stack/mtu/auto-route
        assert_eq!(v["tun"]["enable"], Value::Bool(true));
        assert_eq!(v["tun"]["strict-route"], Value::Bool(true));
        assert_eq!(v["tun"]["mtu"], Value::Number(9000.into()));
        assert_eq!(v["tun"]["stack"], Value::String("mixed".into()));
        assert_eq!(
            v["tun"]["route-exclude-address"],
            Value::Sequence(vec![Value::String("169.254.0.0/16".into())])
        );

        // dns 深度合并：fake-ip-filter 覆写，nameserver-policy 新增，原 listen 保留，空 fallback-filter 不注入
        assert_eq!(v["dns"]["listen"], Value::String("0.0.0.0:1053".into()));
        assert_eq!(
            v["dns"]["fake-ip-filter"],
            Value::Sequence(vec![
                Value::String("*.lan".into()),
                Value::String("+.local".into()),
                Value::String("+.argotunnel.com".into()),
            ])
        );
        assert_eq!(
            v["dns"]["nameserver-policy"]["+.corp.local"],
            Value::String("10.0.0.53".into())
        );
        assert!(!v["dns"]
            .as_mapping()
            .unwrap()
            .contains_key(Value::String("fallback-filter".into())));

        // sniffer.sniff 深度合并：原有 HTTP 保留不被空占位清空，新增 QUIC
        assert_eq!(
            v["sniffer"]["sniff"]["HTTP"]["override-destination"],
            Value::Bool(true)
        );
        assert_eq!(
            v["sniffer"]["sniff"]["QUIC"]["ports"],
            Value::Sequence(vec![Value::Number(443.into())])
        );

        // 新建非空 section 写入，空 experimental 占位不污染顶层
        assert_eq!(v["ntp"]["enable"], Value::Bool(true));
        assert_eq!(v["ntp"]["server"], Value::String("time.apple.com".into()));
        assert!(!v
            .as_mapping()
            .unwrap()
            .contains_key(Value::String("experimental".into())));
    }

    #[test]
    fn cover_yaml_explicit_empty_array_and_false_override_base() {
        let s = NetworkSettings {
            tun: TunSettings {
                enable: true,
                route_exclude_address: vec!["192.168.0.0/16".into()],
                ..TunSettings::default()
            },
            ..NetworkSettings::default()
        };
        let cover = "tun:
  enable: false
  route-exclude-address: []
";
        let out = merge_with_cover(
            MergeContext {
                settings: &s,
                overrides: &Overrides::default(),
                subscription: None,
            },
            Some(cover),
        )
        .expect("显式空数组/false 覆盖应成功");
        let v: Value = serde_yaml::from_str(&out.config).unwrap();
        assert_eq!(v["tun"]["enable"], Value::Bool(false));
        assert_eq!(v["tun"]["route-exclude-address"], Value::Sequence(vec![]));
    }

    #[test]
    fn cover_yaml_invalid_syntax_or_non_mapping_returns_error() {
        let s = NetworkSettings::default();
        let o = Overrides::default();
        let e1 = merge_with_cover(
            MergeContext {
                settings: &s,
                overrides: &o,
                subscription: None,
            },
            Some("tun: [broken"),
        )
        .unwrap_err();
        assert!(e1.message.contains("cover.yaml 解析失败"));

        let e2 = merge_with_cover(
            MergeContext {
                settings: &s,
                overrides: &o,
                subscription: None,
            },
            Some("- just-a-list"),
        )
        .unwrap_err();
        assert!(e2.message.contains("cover.yaml 顶层必须是 YAML 映射"));
    }
}
