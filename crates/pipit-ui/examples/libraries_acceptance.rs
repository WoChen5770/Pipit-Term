//! Native visual acceptance harness using the production AppShell and a disposable Vault.
//! Run with `cargo run -p pipit-ui --example libraries_acceptance` (920×640),
//! or append `-- --wide` for the 1280×800 reference layout.

use std::sync::Arc;

use gpui_kit::component::{ThemeMode, TitleBar};
use gpui_kit::test::TestWindowExt;
use gpui_kit::*;
use parking_lot::RwLock;
use pipit_core::{
    AppLanguage, AppearanceMode, HostProfile, NoteRecord, ProtocolConfig, SecretText,
    SessionRegistry, SettingsStore, SnippetRecord, TelnetConfig, VaultRecordMeta,
};
use pipit_ui::{
    AppShell, NewTab, QuickConnect, Quit, ThemeRegistry, ToggleAppearance, ToggleCommandPalette,
    apply_ui_theme,
};
use pipit_vault::VaultService;
use uuid::Uuid;

struct AcceptanceResources {
    _runtime: tokio::runtime::Runtime,
    _directory: tempfile::TempDir,
}
impl Global for AcceptanceResources {}

fn main() {
    let arguments: Vec<_> = std::env::args().collect();
    let capture = arguments
        .iter()
        .find_map(|arg| arg.strip_prefix("--capture="))
        .map(std::path::PathBuf::from);
    let light = arguments.iter().any(|arg| arg == "--light");
    let english = arguments.iter().any(|arg| arg == "--en");
    let (window_width, window_height) = if std::env::args().any(|arg| arg == "--wide") {
        (1280., 800.)
    } else {
        (920., 640.)
    };
    let directory = tempfile::Builder::new()
        .prefix("pipit-libraries-acceptance-")
        .tempdir()
        .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let runtime_handle = runtime.handle().clone();
    let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
    vault.initialize("disposable acceptance fixture").unwrap();
    let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
    settings
        .update(|settings| {
            settings.language = if english {
                AppLanguage::En
            } else {
                AppLanguage::ZhCn
            };
            settings.appearance_mode = if light {
                AppearanceMode::Light
            } else {
                AppearanceMode::Dark
            };
            settings.reduce_motion = true;
        })
        .unwrap();
    // Reference content is confined to this temporary Vault. Hosts never resolve to real endpoints.
    let mut groups = std::collections::HashMap::new();
    let mut hosts = std::collections::HashMap::new();
    for (id, name, group) in [
        ("web1", "prod-web-01", "Production"),
        ("web2", "prod-web-02", "Production"),
        ("stage", "staging-api", "Staging"),
        ("db", "prod-db-primary", "Production"),
        ("home", "home-nas", "Home Lab"),
    ] {
        let group_id = *groups
            .entry(group)
            .or_insert_with(|| vault.create_group_in(group, None).unwrap().meta.id);
        let host = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: name.into(),
                group_id: Some(group_id),
                tags: Vec::new(),
                protocol: ProtocolConfig::Telnet(TelnetConfig::new("example.invalid", 23)),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();
        hosts.insert(id, host.meta.id);
    }
    let folders = ["开发常用", "Docker", "Nginx", "系统运维", "网络诊断"]
        .map(|name| (name, vault.save_snippet_folder(name, None).unwrap().meta.id))
        .into_iter()
        .collect::<std::collections::HashMap<_, _>>();
    let notebooks = ["运维手册", "故障复盘", "学习记录"]
        .map(|name| (name, vault.save_note_folder(name, None).unwrap().meta.id))
        .into_iter()
        .collect::<std::collections::HashMap<_, _>>();
    for (title, folder, description, command, usage, tags, favorite, trigger) in [
        (
            "检查 HTTP 响应时间",
            "网络诊断",
            "查看 DNS、连接与整体请求耗时。",
            "curl -o /dev/null -s \\\n  -w \"DNS: %{time_namelookup}s\\nTotal: %{time_total}s\\n\" \\\n  \"{{url:https://example.com}}\"",
            "适合快速判断请求延迟。默认只输出时间信息。",
            "只读,网络",
            false,
            "",
        ),
        (
            "清理过期构建缓存",
            "Docker",
            "删除指定时间之前未使用的 Docker 构建缓存。",
            "docker builder prune --filter \"until={{hours:168}}h\"",
            "该命令会修改本地缓存，Docker 将在执行时询问确认。请先确认保留时间。",
            "清理",
            false,
            "",
        ),
        (
            "查看服务最近日志",
            "系统运维",
            "通过 journalctl 定位服务异常。",
            "journalctl -u {{unit:nginx}} \\\n  --since \"{{since:1 hour ago}}\" --no-pager -n 100",
            "unit 为 systemd 服务名，since 支持相对时间或日期。",
            "只读,日志",
            false,
            "",
        ),
        (
            "查找占用端口的进程",
            "网络诊断",
            "定位监听指定端口的服务。",
            "lsof -nP -iTCP:{{port:8080}} -sTCP:LISTEN",
            "port 为需要检查的 TCP 端口。查看其他用户的进程可能需要 sudo 权限。",
            "只读,网络",
            false,
            "",
        ),
        (
            "磁盘与内存概览",
            "系统运维",
            "一次查看磁盘、内存与系统负载。",
            "df -h\nfree -m\nuptime",
            "适合登录后快速了解系统状态。",
            "只读,监控",
            true,
            "",
        ),
        (
            "检查并重载 Nginx",
            "Nginx",
            "先检查配置语法，再平滑重载服务。",
            "sudo nginx -t && sudo systemctl reload nginx",
            "配置检查通过后才会重载。使用前确认当前用户具备 sudo 权限。",
            "配置",
            false,
            "",
        ),
        (
            "查看容器资源占用",
            "Docker",
            "查看容器的 CPU、内存与网络使用情况。",
            "docker stats --no-stream \\\n  --format \"table {{.Name}}\\t{{.CPUPerc}}\\t{{.MemUsage}}\"",
            "输出当前容器的资源快照，适合快速判断资源瓶颈。",
            "只读,监控",
            true,
            "",
        ),
        (
            "查看容器日志",
            "Docker",
            "按服务查看最近日志，持续跟踪新输出。",
            "docker compose logs --follow \\\n  --tail={{lines:200}} {{service:web}}",
            "在 compose.yaml 所在目录使用。服务名留空时查看全部服务的日志，按 Ctrl + C 结束跟踪。",
            "只读,日志",
            true,
            "",
        ),
        (
            "打印一行输出",
            "开发常用",
            "输入 sout 后按 Tab，在光标处展开为 System.out.println()。",
            "System.out.println()",
            "在终端中输入缩写后按 Tab，片段将替换当前光标前的缩写。展开后可以继续编辑内容。",
            "Java,快捷输入",
            true,
            "sout",
        ),
    ] {
        let mut record = SnippetRecord::new(title, command);
        record.folder_id = Some(folders[folder]);
        record.description = Some(description.into());
        record.usage_notes = Some(usage.into());
        record.tags = tags.split(',').map(str::to_owned).collect();
        record.favorite = favorite;
        if !trigger.is_empty() {
            record.trigger = Some(trigger.into());
            record.language = Some("java".into());
        }
        vault.save_snippet(record).unwrap();
    }
    for (title, folder, tags, linked, markdown) in [
        (
            "Linux 权限学习笔记",
            "学习记录",
            "Linux",
            "",
            "## 读懂文件权限\n\n`rwx` 分别表示读、写、执行，三组权限对应所有者、所属组和其他用户。\n\n```shell\nls -lah\nstat README.md\n```\n\n## 常用约定\n\n- 配置文件一般不需要执行权限\n- 脚本执行前确认所有者和内容\n- 尽量按最小范围调整权限\n\n> `chmod 777` 会给所有人写入与执行权限，通常不适合作为权限问题的通用处理方式。",
        ),
        (
            "家庭实验室网络规划",
            "学习记录",
            "网络,Home Lab",
            "home",
            "## 网络分区\n\n- VLAN 10：设备管理\n- VLAN 20：基础服务\n- VLAN 30：IoT 设备\n\n## 约定\n\n管理入口仅允许从管理网段访问。NAS 与虚拟机使用固定地址，便于维护。\n\n## 后续计划\n\n- [ ] 补充设备拓扑图\n- [ ] 记录防火墙规则\n- [ ] 验证跨网段 DNS 解析",
        ),
        (
            "Nginx 配置速查",
            "运维手册",
            "Nginx,配置",
            "",
            "## 常用路径\n\n- 主配置：`/etc/nginx/nginx.conf`\n- 站点配置：`/etc/nginx/conf.d/`\n- 访问日志：`/var/log/nginx/access.log`\n\n## 检查配置\n\n```shell\nsudo nginx -t\nsudo nginx -T\n```\n\n## 平滑重载\n\n语法检查通过后执行重载，保留现有连接。\n\n```shell\nsudo nginx -t && sudo systemctl reload nginx\n```",
        ),
        (
            "磁盘空间告警复盘",
            "故障复盘",
            "磁盘,日志",
            "web1",
            "## 事件概览\n\n服务在晚高峰触发磁盘使用率告警，根因是应用日志没有正确轮转。\n\n## 排查过程\n\n先查看各挂载点的使用情况，再定位大目录。\n\n```shell\ndf -h\ndu -h --max-depth=1 /var/log | sort -h\n```\n\n## 处理与改进\n\n- [x] 修复日志轮转配置\n- [x] 增加磁盘用量监控\n- [ ] 将日志留存策略写入部署文档\n\n> 清理日志前先确认留存要求，避免丢失排查依据。",
        ),
        (
            "生产环境发布清单",
            "运维手册",
            "发布,Nginx,pin",
            "web1,web2",
            "适用于 Web 服务的常规发布。两台节点采用滚动更新，一次只操作一台。\n\n> 发布前确认监控正常、回滚版本可用，并与值班同学确认发布窗口。\n\n## 发布前\n\n- [x] 确认目标版本与变更范围\n- [x] 在预发布环境完成验证\n- [ ] 记录当前镜像版本\n- [ ] 确认数据库变更兼容旧版本\n\n## 滚动更新\n\n将当前节点从流量池摘除，再拉取镜像并重建服务。\n\n```shell\ndocker compose pull web\ndocker compose up -d --no-deps web\n```\n\n## 验证结果\n\n观察错误率、响应时间和业务日志，确认稳定后再更新下一台。\n\n```shell\ncurl -fsS http://127.0.0.1:8080/health\ndocker compose logs --tail=50 web\n```\n\n## 回滚\n\n将镜像版本改回发布前记录的版本，重新部署并验证健康检查。",
        ),
        (
            "Docker 日常排查手册",
            "运维手册",
            "Docker,排障,pin",
            "",
            "先看现象，再逐层缩小范围。把常用检查步骤留在这里，下次排查可以直接开始。\n\n## 01 / 确认容器状态\n\n查看服务是否启动，以及健康检查是否通过。优先关注 **Exited** 和 **Restarting** 状态。\n\n```shell\ndocker compose ps\ndocker compose top\n```\n\n> 排查时先保留现场。记录错误时间、容器状态与关键日志，再考虑重启。\n\n## 02 / 查看最近日志\n\n先取最近 200 行，必要时再增加时间范围。\n\n```shell\ndocker compose logs --tail=200 --timestamps web\n```\n\n## 03 / 排除资源瓶颈\n\n- [ ] 检查 CPU 与内存占用\n- [ ] 确认磁盘有足够可用空间\n- [ ] 查看是否存在 OOM 记录\n\n```shell\ndocker stats --no-stream\ndf -h\n```\n\n## 记录结论\n\n将根因、处理方式与后续改进补充到故障复盘，方便下一次检索。",
        ),
    ] {
        vault
            .save_note(
                NoteRecord {
                    meta: VaultRecordMeta::new(Uuid::nil()),
                    title: title.into(),
                    folder_id: Some(notebooks[folder]),
                    tags: tags.split(',').map(str::to_owned).collect(),
                    linked_host_ids: linked.split_terminator(',').map(|id| hosts[id]).collect(),
                    body_markdown: SecretText::new(markdown),
                },
                None,
            )
            .unwrap();
    }
    eprintln!("Disposable acceptance data: {}", directory.path().display());
    let evidence = capture.clone().unwrap_or_else(|| {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../测试/片段笔记库验收")
    });
    std::fs::create_dir_all(&evidence).unwrap();
    let data_path = directory.path().to_owned();
    gpui_kit::application().with_assets(pipit_ui::CrispIconAssets).run(move |cx| {
        gpui_kit::init(cx);
        gpui_kit::component::set_locale(if english { "en" } else { "zh-CN" });
        let themes = Arc::new(RwLock::new(ThemeRegistry::new()));
        let settings_snapshot = settings.snapshot();
        let theme = themes.write().resolve_active_theme(settings_snapshot.appearance_mode,
            &settings_snapshot.dark_theme_id, &settings_snapshot.light_theme_id, !light).clone();
        apply_ui_theme(if light { ThemeMode::Light } else { ThemeMode::Dark }, &theme, cx);
        cx.set_global(AcceptanceResources { _runtime: runtime, _directory: directory });
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-t", NewTab, None),
            KeyBinding::new("cmd-k", QuickConnect, None),
            KeyBinding::new("cmd-shift-p", ToggleCommandPalette, None),
        ]);
        cx.set_menus(vec![Menu { name: "资源库验收".into(), disabled: false, items: vec![
            MenuItem::action("新建本地终端", NewTab),
            MenuItem::action("切换深浅色", ToggleAppearance),
            MenuItem::action("退出验收窗口", Quit),
        ] }]);
        let mut options = TitleBar::window_options();
        options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(None, size(px(window_width), px(window_height)), cx)));
        options.window_min_size = Some(size(px(720.), px(480.)));
        if let Some(titlebar) = &mut options.titlebar { titlebar.title = Some("PipitTerm · 资源库验收".into()); }
        let (handle, _) = gpui_kit::open_window(options, cx, |window, cx| {
            eprintln!("Native window scale: {}", window.scale_factor());
            std::fs::write(evidence.join("原生窗口信息.txt"), format!("临时 Vault：{}\n原生窗口 scale：{}\n实现：pipit-ui::AppShell\n窗口：TitleBar::window_options()，{window_width}×{window_height}\n", data_path.display(), window.scale_factor())).unwrap();
            cx.new(|cx| AppShell::new(Arc::new(SessionRegistry::new()), vault, settings, themes, runtime_handle, window, cx))
        }).unwrap();
        cx.activate(true);
        if let Some(capture) = capture {
            cx.spawn(async move |cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(350)).await;
                for (name, actions) in [
                    ("snippets", vec!["rail-snippets"]),
                    ("snippet-editor", vec!["snippet-edit"]),
                    ("notes", vec!["rail-notes"]),
                    ("note-source", vec!["note-toggle-preview"]),
                    ("note-menu", vec!["note-more"]),
                ] {
                    cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                        window.render_frame(cx);
                        for action in actions {
                            window.click(action, cx);
                            window.render_frame(cx);
                        }
                    }).unwrap());
                    cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
                    cx.update(|cx| cx.update_window(handle.into(), |_, window, cx| {
                        window.render_frame(cx);
                        window.render_to_image().unwrap().save(capture.join(format!("{name}.png"))).unwrap();
                    }).unwrap());
                }
                cx.update(|cx| cx.quit());
            }).detach();
        }
    });
}
