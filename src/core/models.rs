//! 数据模型：网络设置、订阅、用户覆盖、代理节点。
//! 字段与默认值严格遵循 docs/superpowers/plans/2026-08-10-mihomo-tui.md §2。

use serde::{Deserialize, Serialize};

use crate::core::settings::generate_secret;

/// 运行方式：systemd（systemctl 管理，默认）/ direct（TUI 直接管理进程）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunMode {
    /// systemd 服务管理（Linux 默认）
    Systemd,
    /// 直接进程模式：TUI 管理进程（Windows 唯一运行方式）
    Direct,
}

// #[default] 不能平台分支，故手写 impl；Linux 上与 derive 等价（clippy derivable_impls 豁免）。
#[allow(clippy::derivable_impls)]
impl Default for RunMode {
    fn default() -> Self {
        #[cfg(windows)]
        {
            RunMode::Direct
        }
        #[cfg(not(windows))]
        {
            RunMode::Systemd
        }
    }
}

/// 内置规则目标（不可用作组名/节点名）。
pub const BUILTIN_TARGETS: [&str; 7] = [
    "DIRECT",
    "REJECT",
    "REJECT-DROP",
    "COMPATIBLE",
    "PASS",
    "PASS-RULE",
    "GLOBAL",
];

/// 网络段配置（等价于 mihomo config.yaml 的网络字段 + secret）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkSettings {
    /// "rule" | "global" | "direct"
    pub mode: String,
    pub ipv6: bool,
    #[serde(alias = "allow-lan")]
    pub allow_lan: bool,
    /// 7890
    pub port: u16,
    /// 7891
    #[serde(alias = "socks-port")]
    pub socks_port: u16,
    /// 7892
    #[serde(alias = "mixed-port")]
    pub mixed_port: u16,
    /// "info"
    #[serde(alias = "log-level")]
    pub log_level: String,
    /// "127.0.0.1:9090"
    #[serde(alias = "external-controller")]
    pub external_controller: String,
    /// 随机 32 hex（每次 Default 重新生成）
    pub secret: String,
    /// 运行方式（TUI 侧设置，不写入 config.yaml）
    #[serde(default, alias = "run-mode")]
    pub run_mode: RunMode,
    /// mihomo 可执行文件路径（Windows 专用，存 settings.toml；
    /// Linux 走 root 侧 /etc/mihomo-tui/mihomo.conf，本字段恒为空）
    #[serde(default, alias = "mihomo-bin")]
    pub mihomo_bin: String,
    pub tun: TunSettings,
    pub dns: DnsSettings,
}

impl Default for NetworkSettings {
    fn default() -> Self {
        Self {
            mode: "rule".into(),
            ipv6: false,
            allow_lan: false,
            port: 7890,
            socks_port: 7891,
            mixed_port: 7892,
            log_level: "info".into(),
            external_controller: "127.0.0.1:9090".into(),
            secret: generate_secret(),
            run_mode: RunMode::default(),
            mihomo_bin: String::new(),
            tun: TunSettings::default(),
            dns: DnsSettings::default(),
        }
    }
}

/// TUN 段配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TunSettings {
    pub enable: bool,
    /// "system" | "gvisor" | "mixed"
    pub stack: String,
    #[serde(alias = "auto-route")]
    pub auto_route: bool,
    /// 是否自动重定向（依赖 auto-route 与 CAP_NET_ADMIN）；三态，默认不配置（None→不写键，由 mihomo 自行决定）
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "auto-redirect"
    )]
    pub auto_redirect: Option<bool>,
    /// 是否自动检测出口接口；三态，默认不配置（None→不写键，由 mihomo 自行决定）
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "auto-detect-interface"
    )]
    pub auto_detect_interface: Option<bool>,
    /// 启用 auto-route 时排除的自定义网段（IPv4/IPv6 CIDR 数组，如 192.168.0.0/16、fc00::/7）；为空时不写键
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        alias = "route-exclude-address"
    )]
    pub route_exclude_address: Vec<String>,
    #[serde(alias = "dns-hijack")]
    pub dns_hijack: Vec<String>,
    pub mtu: u16,
}

impl Default for TunSettings {
    fn default() -> Self {
        Self {
            enable: false,
            stack: "mixed".into(),
            auto_route: true,
            auto_redirect: None,
            auto_detect_interface: None,
            route_exclude_address: Vec::new(),
            dns_hijack: vec!["any:53".into()],
            mtu: 9000,
        }
    }
}

/// DNS 段配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DnsSettings {
    pub enable: bool,
    pub listen: String,
    /// "fake-ip" | "redir-host"
    #[serde(alias = "enhanced-mode")]
    pub enhanced_mode: String,
    #[serde(alias = "fake-ip-range")]
    pub fake_ip_range: String,
    pub nameserver: Vec<String>,
    #[serde(alias = "default-nameserver")]
    pub default_nameserver: Vec<String>,
    pub fallback: Vec<String>,
    #[serde(alias = "fake-ip-filter")]
    pub fake_ip_filter: Vec<String>,
}

impl Default for DnsSettings {
    fn default() -> Self {
        Self {
            enable: true,
            listen: "0.0.0.0:1053".into(),
            enhanced_mode: "fake-ip".into(),
            fake_ip_range: "198.18.0.1/16".into(),
            nameserver: vec!["https://doh.pub/dns-query".into()],
            default_nameserver: vec!["223.5.5.5".into()],
            // fallback 默认用国内可达 DoT（阿里云 + DNSPod 双冗余）。
            // 历史故障：8.8.4.4:853 在中国大陆网络不可达，导致 mihomo 国外域名解析全失败
            // （"all DNS requests failed"），走代理的国外端点全部不可用。
            // default_nameserver 223.5.5.5 负责 bootstrap 解析这两个 DoT 域名，端口用默认 853。
            fallback: vec!["tls://dns.alidns.com".into(), "tls://dot.pub".into()],
            fake_ip_filter: vec!["*.lan".into(), "+.local".into()],
        }
    }
}

/// 一条订阅。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Subscription {
    pub name: String,
    pub url: String,
    /// RFC3339 时间串
    #[serde(default)]
    pub last_fetch: Option<String>,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub cache: Option<SubscriptionCache>,
}

/// 订阅解析缓存（保真，供合并器原样输出）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SubscriptionCache {
    pub proxies: Vec<ProxyNode>,
    /// 原始组映射（保真再输出）
    pub proxy_groups: Vec<serde_yaml::Value>,
    /// 原始规则串
    pub rules: Vec<String>,
    /// RFC3339 时间串
    pub fetched_at: String,
}

/// 代理节点（名称 + 类型 + 完整 yaml 映射保真）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProxyNode {
    pub name: String,
    /// ss|vmess|vless|trojan|ssr|hysteria2|tuic
    pub kind: String,
    /// 完整节点映射（保真再输出）
    pub yaml: serde_yaml::Value,
}

/// 用户覆盖配置（自定义规则；groups 已废弃，仅保留反序列化以迁移旧数据）。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Overrides {
    /// 已废弃：仅用于读取旧 overrides.toml 迁移（启动时清空），合并器/UI 不再使用。
    #[serde(default)]
    pub groups: Vec<UserGroup>,
    #[serde(default)]
    pub rules: Vec<UserRule>,
}

/// 自定义规则组（已废弃：仅用于反序列化旧 overrides.toml 以启动迁移，不再创建）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UserGroup {
    pub name: String,
    /// "select" | "url-test" | "fallback"
    pub group_type: String,
    #[serde(default = "default_test_url")]
    pub url: String,
    #[serde(default = "default_group_interval")]
    pub interval: u64,
    #[serde(default)]
    pub tolerance: u64,
    /// 组员 = 节点名 / 其他策略组名 / 内置目标名（如 DIRECT）
    #[serde(default)]
    pub proxies: Vec<String>,
}

/// 测速 URL 默认值。
pub fn default_test_url() -> String {
    "http://www.gstatic.com/generate_204".into()
}

/// 组测速间隔默认值（秒）。
pub fn default_group_interval() -> u64 {
    300
}

/// 自定义规则。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UserRule {
    /// DOMAIN|DOMAIN-SUFFIX|DOMAIN-KEYWORD|GEOSITE|GEOIP|IP-CIDR|IP-CIDR6|SRC-IP-CIDR|PROCESS-NAME|MATCH
    pub rule_type: String,
    /// MATCH 时为空串
    pub payload: String,
    pub target: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_defaults() {
        let s = NetworkSettings::default();
        assert_eq!(s.mode, "rule");
        assert!(!s.ipv6);
        assert!(!s.allow_lan);
        assert_eq!(s.port, 7890);
        assert_eq!(s.socks_port, 7891);
        assert_eq!(s.mixed_port, 7892);
        assert_eq!(s.log_level, "info");
        assert_eq!(s.external_controller, "127.0.0.1:9090");
    }

    #[test]
    fn tun_defaults() {
        let t = TunSettings::default();
        assert!(!t.enable);
        assert_eq!(t.stack, "mixed");
        assert!(t.auto_route);
        assert!(t.auto_redirect.is_none());
        assert!(t.auto_detect_interface.is_none());
        assert!(t.route_exclude_address.is_empty());
        assert_eq!(t.dns_hijack, vec!["any:53"]);
        assert_eq!(t.mtu, 9000);
    }

    #[test]
    fn tun_settings_serde_defaults_for_new_fields() {
        // 缺字段→None（默认/不配置，三态）
        let toml_str = "enable = false\nstack = \"mixed\"\nauto_route = true\ndns_hijack = [\"any:53\"]\nmtu = 9000\n";
        let t: TunSettings = toml::from_str(toml_str).unwrap();
        assert!(t.auto_redirect.is_none());
        assert!(t.auto_detect_interface.is_none());
        // 显式 true→Some(true)，roundtrip 通过
        let t2 = TunSettings {
            auto_redirect: Some(true),
            auto_detect_interface: Some(true),
            ..TunSettings::default()
        };
        let body = toml::to_string(&t2).unwrap();
        assert!(body.contains("auto_redirect"));
        assert!(body.contains("auto_detect_interface"));
        let back: TunSettings = toml::from_str(&body).unwrap();
        assert_eq!(back.auto_redirect, Some(true));
        assert_eq!(back.auto_detect_interface, Some(true));
        // 显式 false→Some(false)，roundtrip 通过
        let t3 = TunSettings {
            auto_redirect: Some(false),
            auto_detect_interface: Some(false),
            ..TunSettings::default()
        };
        let body3 = toml::to_string(&t3).unwrap();
        assert!(body3.contains("auto_redirect"));
        assert!(body3.contains("auto_detect_interface"));
        let back3: TunSettings = toml::from_str(&body3).unwrap();
        assert_eq!(back3.auto_redirect, Some(false));
        assert_eq!(back3.auto_detect_interface, Some(false));
        // 缺字段往返：None 不写键
        let t_none = TunSettings::default();
        let body_none = toml::to_string(&t_none).unwrap();
        assert!(!body_none.contains("auto_redirect"));
        assert!(!body_none.contains("auto_detect_interface"));
        let back_none: TunSettings = toml::from_str(&body_none).unwrap();
        assert!(back_none.auto_redirect.is_none());
        assert!(back_none.auto_detect_interface.is_none());
        // 旧 bool 兼容：手写 TOML auto_redirect = true 能解析为 Some(true)（存量用户迁移）
        let legacy_true: TunSettings =
            toml::from_str("enable = false\nstack = \"mixed\"\nauto_route = true\nauto_redirect = true\nauto_detect_interface = true\ndns_hijack = [\"any:53\"]\nmtu = 9000\n").unwrap();
        assert_eq!(legacy_true.auto_redirect, Some(true));
        assert_eq!(legacy_true.auto_detect_interface, Some(true));
        let legacy_false: TunSettings =
            toml::from_str("enable = false\nstack = \"mixed\"\nauto_route = true\nauto_redirect = false\nauto_detect_interface = false\ndns_hijack = [\"any:53\"]\nmtu = 9000\n").unwrap();
        assert_eq!(legacy_false.auto_redirect, Some(false));
        assert_eq!(legacy_false.auto_detect_interface, Some(false));
        assert!(legacy_false.route_exclude_address.is_empty());
    }

    #[test]
    fn tun_route_exclude_address_serde() {
        // 缺字段 → 空 Vec
        let toml_str = "enable = false\nstack = \"mixed\"\nauto_route = true\ndns_hijack = [\"any:53\"]\nmtu = 9000\n";
        let t: TunSettings = toml::from_str(toml_str).unwrap();
        assert!(t.route_exclude_address.is_empty());

        // 空数组序列化不写键，往返为空
        let body_empty = toml::to_string(&TunSettings::default()).unwrap();
        assert!(!body_empty.contains("route_exclude_address"));

        // 显式空数组也能反序列化
        let with_empty = format!("{toml_str}route_exclude_address = []\n");
        let t_explicit_empty: TunSettings = toml::from_str(&with_empty).unwrap();
        assert!(t_explicit_empty.route_exclude_address.is_empty());

        // 非空数组序列化写键，往返一致
        let t_set = TunSettings {
            route_exclude_address: vec!["192.168.0.0/16".into(), "fc00::/7".into()],
            ..TunSettings::default()
        };
        let body = toml::to_string(&t_set).unwrap();
        assert!(body.contains("route_exclude_address"));
        let back: TunSettings = toml::from_str(&body).unwrap();
        assert_eq!(
            back.route_exclude_address,
            vec!["192.168.0.0/16", "fc00::/7"]
        );
    }

    #[test]
    fn dns_defaults() {
        let d = DnsSettings::default();
        assert!(d.enable);
        assert_eq!(d.listen, "0.0.0.0:1053");
        assert_eq!(d.enhanced_mode, "fake-ip");
        assert_eq!(d.fake_ip_range, "198.18.0.1/16");
        assert_eq!(d.nameserver, vec!["https://doh.pub/dns-query"]);
        assert_eq!(d.default_nameserver, vec!["223.5.5.5"]);
        assert_eq!(d.fallback, vec!["tls://dns.alidns.com", "tls://dot.pub"]);
        assert_eq!(d.fake_ip_filter, vec!["*.lan", "+.local"]);
    }

    #[test]
    fn secret_is_32_hex() {
        let s = NetworkSettings::default();
        assert_eq!(s.secret.len(), 32);
        assert!(s.secret.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn builtin_targets() {
        assert_eq!(BUILTIN_TARGETS.len(), 7);
        assert!(BUILTIN_TARGETS.contains(&"DIRECT"));
        assert!(BUILTIN_TARGETS.contains(&"GLOBAL"));
    }

    #[test]
    fn default_group_helpers() {
        assert_eq!(default_test_url(), "http://www.gstatic.com/generate_204");
        assert_eq!(default_group_interval(), 300);
    }

    /// RunMode 序列化：settings.toml 值为小写字符串，缺省为 systemd。
    /// 注：toml 0.9 顶层必须是表（裸枚举 to_string 报 UnsupportedType），
    /// 故经包装结构验证小写形式。
    #[test]
    fn run_mode_serde_roundtrip() {
        use crate::core::models::RunMode;
        #[derive(serde::Serialize, serde::Deserialize)]
        struct Wrap {
            run_mode: RunMode,
        }
        assert_eq!(
            toml::to_string(&Wrap {
                run_mode: RunMode::Systemd
            })
            .unwrap(),
            "run_mode = \"systemd\"\n"
        );
        assert_eq!(
            toml::to_string(&Wrap {
                run_mode: RunMode::Direct
            })
            .unwrap(),
            "run_mode = \"direct\"\n"
        );
        assert_eq!(
            toml::from_str::<Wrap>("run_mode = \"systemd\"")
                .unwrap()
                .run_mode,
            RunMode::Systemd
        );
        assert_eq!(
            toml::from_str::<Wrap>("run_mode = \"direct\"")
                .unwrap()
                .run_mode,
            RunMode::Direct
        );
        assert_eq!(
            RunMode::default(),
            if cfg!(windows) {
                RunMode::Direct
            } else {
                RunMode::Systemd
            }
        );
    }

    /// Windows 字段：settings.toml 读写往返 + 缺省空串。
    #[test]
    fn mihomo_bin_field_serde() {
        let s = NetworkSettings {
            secret: "c".repeat(32),
            ..NetworkSettings::default()
        };
        assert_eq!(s.mihomo_bin, "");
        let body = toml::to_string(&s).unwrap();
        assert!(body.contains("mihomo_bin"));
        let back: NetworkSettings = toml::from_str(&body).unwrap();
        assert_eq!(back.mihomo_bin, "");
        // 旧文件无该字段也能反序列化（serde default）
        let old: NetworkSettings =
            toml::from_str(&body.replace("\nmihomo_bin = \"\"", "")).unwrap();
        assert_eq!(old.mihomo_bin, "");
    }
}
