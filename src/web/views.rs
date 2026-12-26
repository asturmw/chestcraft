//! HTML views (maud). Markup follows the UI contract (docs/ui-handoff.md, section 5) and the
//! design session's prototypes (`design/proto/` on the `design` branch): the app shell, the
//! folder browser and the gate pages. Screens the design hasn't delivered yet keep
//! provisional markup inside a `.panel` (styled by `assets/provisional.css`).

use super::assets;
use crate::i18n::{I18n, Lang};
use maud::{DOCTYPE, Markup, PreEscaped, html};
use std::sync::LazyLock;

/// Per-request rendering context.
#[derive(Clone)]
pub struct Ctx<'a> {
    pub i18n: &'a I18n,
    pub lang: Lang,
    /// `light`, `dark`, or None to follow the system.
    pub theme: Option<&'static str>,
    pub skin: String,
    /// `frosted` or `clear`.
    pub glass: &'static str,
    /// Panel opacity step 1–5; None keeps the skin's own.
    pub opacity: Option<u8>,
    /// `vim`, `standard` or `off`.
    pub keys: &'static str,
    /// What shows behind the panels.
    pub backdrop: Backdrop,
    pub signed_in: bool,
    /// Signed in with the admin role (dashboard link).
    pub admin: bool,
    pub user_name: Option<&'a str>,
    /// CSRF token of the session, for forms.
    pub csrf: Option<&'a str>,
    pub tz: &'a jiff::tz::TimeZone,
    /// Scripts the page loads (asset paths).
    pub scripts: Vec<&'static str>,
    /// Extra stylesheets the page links (URLs).
    pub styles: Vec<String>,
    /// This page's path: pages for visitors without an account get a language switch.
    pub lang_switch: Option<String>,
    /// Show the app's name in the header (not on a visitor's password page).
    pub brand: bool,
    /// Where the brand links to: `/`, a share's top for its visitors (`/` would send them
    /// to the sign-in page), or nowhere (None: plain text).
    pub brand_href: Option<String>,
    /// Offer visitors the sign-in link in the app bar (not on share pages: the people a
    /// link was sent to have no account).
    pub sign_in: bool,
    /// The sidebar (folder tree, free space, links) and the current section.
    pub nav: Option<Nav>,
    /// Skins an account can switch to in the app bar: (name, display name).
    pub skins: Vec<(String, String)>,
}

/// The `backdrop` block: nothing, a color (from a generated stylesheet) or a picture
/// chosen by the screen's aspect ratio.
#[derive(Debug, Clone, Default)]
pub struct Backdrop {
    /// `none`, `color` or `image`.
    pub state: &'static str,
    /// Steps 0–4.
    pub dim: u8,
    pub blur: u8,
    pub pictures: Option<Pictures>,
    /// Stylesheet that sets the color.
    pub stylesheet: Option<String>,
}

/// The picture of an `image` backdrop.
#[derive(Debug, Clone)]
pub enum Pictures {
    /// URLs for wide, near-square and tall screens (a picture set).
    Shapes([String; 3]),
    /// One picture for every shape, per theme (a skin's own background). Without a light
    /// one the dark one serves both.
    Themed { dark: String, light: Option<String> },
}

/// Where in the app a page belongs: the tab bar marks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Files,
    Search,
    Shares,
    Trash,
    Account,
    Admin,
}

/// The sidebar: readable volumes as a tree (the current one opened along the path), the
/// current volume's free space and, for accounts, the links to shares and trash. On the
/// admin's pages (`admin`) it holds the admin navigation instead (review Q14).
#[derive(Debug, Clone)]
pub struct Nav {
    pub section: Section,
    pub tree: Vec<TreeNode>,
    pub space: Option<SpaceLine>,
    /// Signed in: the number of own active shares.
    pub shares: Option<usize>,
    /// An admin page: the admin navigation with this page marked.
    pub admin: Option<AdminPage>,
}

/// The pages of the admin navigation, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminPage {
    Dashboard,
    Alerts,
    Users,
    Volumes,
    Shares,
    Appearance,
    Audit,
}

impl AdminPage {
    pub const ALL: [AdminPage; 7] = [
        AdminPage::Dashboard,
        AdminPage::Alerts,
        AdminPage::Users,
        AdminPage::Volumes,
        AdminPage::Shares,
        AdminPage::Appearance,
        AdminPage::Audit,
    ];

    /// (link, icon, i18n key of the label).
    fn link(self) -> (&'static str, &'static str, &'static str) {
        match self {
            AdminPage::Dashboard => ("/.cc/admin/dashboard", "shield", "dashboard.title"),
            AdminPage::Alerts => ("/.cc/admin/alerts", "warning", "alerts.title"),
            AdminPage::Users => ("/.cc/admin/users", "user", "users.title"),
            // The sidebar's word for the libraries (review Q25 unifies the wording).
            AdminPage::Volumes => ("/.cc/admin/volumes", "drive", "nav.volumes"),
            AdminPage::Shares => ("/.cc/shares?all=1", "share", "shares.all_title"),
            AdminPage::Appearance => ("/.cc/admin/appearance", "image", "appearance.title"),
            AdminPage::Audit => ("/.cc/admin/audit", "list", "audit.title"),
        }
    }
}

impl Nav {
    /// The sidebar of an admin page.
    pub fn admin(page: AdminPage) -> Nav {
        Nav {
            section: Section::Admin,
            tree: Vec::new(),
            space: None,
            shares: None,
            admin: Some(page),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TreeNode {
    pub label: String,
    pub href: String,
    /// "public", "home only".
    pub tag: Option<String>,
    /// `aria-current`: `page` for this page, `location` for the folders above it.
    pub current: Option<&'static str>,
    /// Filled for the folders on the way to the current one.
    pub children: Vec<TreeNode>,
}

#[derive(Debug, Clone)]
pub struct SpaceLine {
    pub volume: String,
    /// "1.2 TB free of 3.6 TB".
    pub free: String,
    /// 0–100.
    pub used_percent: u8,
}

impl<'a> Ctx<'a> {
    pub fn t(&self, key: &'a str) -> &'a str {
        self.i18n.t(self.lang, key)
    }

    pub fn tf(&self, key: &str, args: &[(&str, &str)]) -> String {
        self.i18n.tf(self.lang, key, args)
    }

    pub fn tn(&self, key: &str, n: u64) -> String {
        self.i18n.tn(self.lang, key, n, &[])
    }

    pub fn tnf(&self, key: &str, n: u64, args: &[(&str, &str)]) -> String {
        self.i18n.tn(self.lang, key, n, args)
    }

    pub fn number(&self, n: u64) -> String {
        self.i18n.number(self.lang, n)
    }

    pub fn size(&self, bytes: u64) -> String {
        self.i18n.size(self.lang, bytes)
    }

    pub fn datetime(&self, unix: i64) -> String {
        self.i18n.datetime(self.lang, unix, self.tz)
    }

    pub fn date(&self, unix: i64) -> String {
        self.i18n.date(self.lang, unix, self.tz)
    }

    /// Local time for a `<time datetime>` attribute: `2026-11-04T21:14`.
    pub fn iso_local(&self, unix: i64) -> String {
        jiff::Timestamp::from_second(unix)
            .map(|ts| crate::i18n::iso_minute(&ts.to_zoned(self.tz.clone())))
            .unwrap_or_default()
    }

    /// [`Self::date`], [`Self::datetime`] and [`Self::iso_local`] of one time.
    pub fn row_times(&self, unix: i64) -> (String, String, String) {
        self.i18n.row_times(self.lang, unix, self.tz)
    }

    pub fn code(&self) -> &str {
        self.i18n.code(self.lang)
    }

    /// A visitor's password page (share password, public-upload unlock): no brand and no
    /// language switch; the language comes from the cookie or the browser.
    pub fn gate(&self) -> Ctx<'a> {
        Ctx {
            brand: false,
            lang_switch: None,
            ..self.clone()
        }
    }

    pub fn with_nav(self, nav: Nav) -> Ctx<'a> {
        Ctx {
            nav: Some(nav),
            ..self
        }
    }

    /// An admin page: the sidebar holds the admin navigation. Only after the admin check.
    pub fn admin_page(self, page: AdminPage) -> Ctx<'a> {
        self.with_nav(Nav::admin(page))
    }
}

static ICONS: LazyLock<String> = LazyLock::new(|| assets::url("icons.svg"));

/// An icon from the sprite (`i-<id>`), decorative.
pub fn icon(id: &str) -> Markup {
    icon_c(id, "")
}

/// An icon with extra classes.
pub fn icon_c(id: &str, extra: &str) -> Markup {
    // Ids are names from the sprite, never user input; anything else would need escaping.
    let plain = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_ ".contains(&b))
    };
    let id = if id.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') {
        id
    } else {
        "file"
    };
    debug_assert!(plain(extra), "{extra}");
    // Written by hand: a long listing has thousands of these.
    let icons = ICONS.as_str();
    let mut svg = String::with_capacity(96 + extra.len() + icons.len() + id.len());
    svg.push_str("<svg class=\"icon");
    if !extra.is_empty() && plain(extra) {
        svg.push(' ');
        svg.push_str(extra);
    }
    svg.push_str("\" aria-hidden=\"true\"><use href=\"");
    svg.push_str(icons);
    svg.push_str("#i-");
    svg.push_str(id);
    svg.push_str("\"/></svg>");
    PreEscaped(svg)
}

/// The app's name with its mark: a link where `Ctx::brand_href` names a target.
fn brand(ctx: &Ctx, class: &str) -> Markup {
    let inner = html! {
        (icon_c("chest", "brand__mark"))
        span class="brand__name" { "chestcraft" }
    };
    html! {
        @if let Some(href) = &ctx.brand_href {
            a class=(class) href=(href) { (inner) }
        } @else {
            span class=(class) { (inner) }
        }
    }
}

/// The skeleton every page shares: head, skip link, backdrop.
fn document(ctx: &Ctx, title: &str, body_class: &str, body: Markup) -> Markup {
    skeleton(ctx, title, body_class, true, body)
}

/// `backdrop`: the page shows the visitor's background (the viewer has its own stage).
fn skeleton(
    ctx: &Ctx,
    title: &str,
    body_class: &str,
    backdrop_block: bool,
    body: Markup,
) -> Markup {
    html! {
        (DOCTYPE)
        html lang=(ctx.code()) data-theme=[ctx.theme] data-skin=(ctx.skin) data-glass=(ctx.glass)
            data-opacity=[ctx.opacity] data-keys=(ctx.keys) {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                meta name="robots" content="noindex, nofollow";
                title { (title) " – chestcraft" }
                link rel="stylesheet" href=(assets::url("tokens.css"));
                link rel="stylesheet" href=(assets::url("app.css"));
                @if let Some(href) = assets::skin_css(&ctx.skin) {
                    link rel="stylesheet" href=(href);
                }
                link rel="stylesheet" href=(assets::url("provisional.css"));
                @if let Some(href) = ctx.backdrop.stylesheet.as_ref().filter(|_| backdrop_block) {
                    link rel="stylesheet" href=(href);
                }
                @for href in &ctx.styles {
                    link rel="stylesheet" href=(href);
                }
                script src=(assets::url("app.js")) defer {}
                @for js in &ctx.scripts {
                    script src=(assets::url(js)) defer {}
                }
            }
            body class=(body_class) {
                a class="skip" href="#main" { (ctx.t("common.skip_to_content")) }
                @if backdrop_block {
                    (backdrop(&ctx.backdrop, ctx.theme))
                }
                (body)
            }
        }
    }
}

/// A page of the app: app bar, sidebar (when the page has one), the `main` element the
/// caller renders (with `id="main"`), anything that floats outside it, and the phone tab
/// bar for accounts.
pub fn app(ctx: &Ctx, title: &str, crumbs: &[Crumb], main: Markup, floating: Markup) -> Markup {
    document(
        ctx,
        title,
        "page page--app",
        html! {
            div class="shell" {
                (appbar(ctx, crumbs))
                div class="layout" {
                    @if let Some(nav) = &ctx.nav {
                        (sidenav(ctx, nav))
                    }
                    (main)
                }
                (floating)
                @if ctx.csrf.is_some() {
                    (tabbar(ctx))
                }
            }
        },
    )
}

/// A page whose screen isn't designed yet: its markup inside a panel.
pub fn layout(ctx: &Ctx, title: &str, main: Markup) -> Markup {
    app(
        ctx,
        title,
        &[],
        html! { main id="main" class="panel" { (main) } },
        html! {},
    )
}

/// A gate page (sign-in, password pages): one card in the middle. The sign-in page keeps
/// the brand and the language switch; visitors' password pages have neither.
pub fn gate(ctx: &Ctx, title: &str, emblem: &str, card: Markup) -> Markup {
    document(
        ctx,
        title,
        "page page--gate",
        html! {
            main class="gate" id="main" {
                @if ctx.brand {
                    (brand(ctx, "brand gate__brand"))
                }
                @if let Some(here) = &ctx.lang_switch {
                    (langswitch(ctx, here))
                }
                section class="gate__card" aria-labelledby="gate-title" {
                    span class="gate__emblem" aria-hidden="true" { (icon(emblem)) }
                    h1 class="gate__title" id="gate-title" { (title) }
                    (card)
                }
            }
        },
    )
}

pub fn langswitch(ctx: &Ctx, here: &str) -> Markup {
    html! {
        nav class="langswitch" aria-label=(ctx.t("common.language")) {
            @for (lang, code, name) in ctx.i18n.languages() {
                @if lang == ctx.lang {
                    span class="langswitch__item" aria-current="true" lang=(code) { (name) }
                } @else {
                    a class="langswitch__item" lang=(code) hreflang=(code)
                        href=(format!("/.cc/lang?set={code}&next={}", super::files::enc(here))) { (name) }
                }
            }
        }
    }
}

fn appbar(ctx: &Ctx, crumbs: &[Crumb]) -> Markup {
    html! {
        header class="appbar" {
            @if let Some(nav) = &ctx.nav {
                @let label = if nav.admin.is_some() { ctx.t("nav.open_admin_menu") } else { ctx.t("nav.open_menu") };
                button class="appbar__menu btn btn--icon" type="button" data-js="nav-toggle"
                    aria-controls="sidenav" aria-expanded="false" aria-label=(label) {
                    (icon("menu"))
                }
            }
            @if ctx.brand {
                (brand(ctx, "brand"))
            }
            @if !crumbs.is_empty() {
                nav class="crumbs" aria-label=(ctx.t("browser.location")) {
                    ol class="crumbs__list" {
                        @for (i, c) in crumbs.iter().enumerate() {
                            li class="crumbs__item" {
                                a class="crumbs__link" href=(c.href)
                                    aria-current=[(i + 1 == crumbs.len()).then_some("page")] { (c.label) }
                            }
                        }
                    }
                }
            }
            div class="appbar__tools" {
                @if ctx.csrf.is_some() && ctx.nav.as_ref().is_none_or(|n| n.section != Section::Search) {
                    (find_field(ctx, "appbar"))
                }
                @if let Some(csrf) = ctx.csrf {
                    (look_switch(ctx, csrf))
                }
                @if ctx.admin {
                    a class="appbar__link appbar__link--admin" href="/.cc/admin/dashboard" {
                        (icon("shield"))
                        span class="appbar__label" { (ctx.t("nav.admin")) }
                    }
                }
                @if let (Some(name), Some(csrf)) = (ctx.user_name, ctx.csrf) {
                    (account_menu(ctx, name, csrf))
                } @else if !ctx.signed_in && ctx.brand && ctx.sign_in {
                    a class="appbar__link" href="/.cc/login" {
                        (icon("user"))
                        span class="appbar__label" { (ctx.t("common.sign_in")) }
                    }
                }
                @if let Some(here) = &ctx.lang_switch {
                    (langswitch(ctx, here))
                }
            }
        }
    }
}

/// The library of the page (the sidebar's current volume): a search starts there.
fn current_volume<'c>(ctx: &'c Ctx) -> Option<&'c str> {
    ctx.nav
        .as_ref()?
        .tree
        .iter()
        .find(|n| n.current.is_some())
        .map(|n| n.label.as_str())
}

/// The one field for filter and search (review Q12), for accounts: a search form that
/// works without script (Enter searches every library, the page's first). On a folder page
/// its input is also the folder's filter (`browser.js` filters while typing). `place`:
/// `appbar` (from 720 px) or `title`, the folder's title row (phones, where the app bar has
/// no room for it).
fn find_field(ctx: &Ctx, place: &'static str) -> Markup {
    let vol = current_volume(ctx);
    let folder = vol.is_some()
        && ctx
            .nav
            .as_ref()
            .is_some_and(|n| n.section == Section::Files);
    let id = format!("find-{place}");
    let (placeholder, hint, js) = if folder {
        ("find.placeholder_folder", "find.hint_folder", "find filter")
    } else {
        ("find.placeholder", "find.hint", "find")
    };
    html! {
        form class="find" data-place=(place) method="get" action="/.cc/search" role="search" data-js="search" {
            label class="filter find__field" for=(id) {
                (icon("search"))
                span class="vh" { (ctx.t(if folder { "find.label_folder" } else { "find.label" })) }
                input class="filter__input" id=(id) type="search" name="q" placeholder=(ctx.t(placeholder))
                    title=(ctx.t(hint)) autocomplete="off" spellcheck="false" enterkeyhint="search" data-js=(js);
                @if ctx.keys != "off" {
                    kbd class="filter__key" { "/" }
                }
            }
            @if let Some(v) = vol {
                input type="hidden" name="vol" value=(v);
            }
        }
    }
}

/// The look button in the app bar (review Q4, Q38; provisional until the design delivers
/// it): one button at every width, its menu holds the theme (dark, light or the system's),
/// the glass, the skins and the way to the background editor. One form posting to the
/// account page with `back`, so the answer returns to this page; `app.js` posts it and
/// reloads, which keeps the scroll position. Without script the menu is a native popover
/// of submit buttons.
fn look_switch(ctx: &Ctx, csrf: &str) -> Markup {
    let themes = [
        ("dark", "account.theme_dark", ctx.theme == Some("dark")),
        ("light", "account.theme_light", ctx.theme == Some("light")),
        ("system", "account.theme_system", ctx.theme.is_none()),
    ];
    let glasses = [
        ("frosted", "backgrounds.glass_frosted"),
        ("clear", "backgrounds.glass_clear"),
    ];
    let skin_name = ctx
        .skins
        .iter()
        .find(|(k, _)| *k == ctx.skin)
        .map(|(_, l)| l.as_str())
        .unwrap_or(ctx.skin.as_str());
    let radio = |field: &str, value: &str, label: &str, on: bool| {
        html! {
            button class="menu__item look__item" type="submit" role="menuitemradio" name=(field) value=(value)
                aria-checked=(on) {
                @if on { (icon("check")) } @else { span class="look__blank" aria-hidden="true" {} }
                span class="menu__text" { span class="menu__label" { (label) } }
            }
        }
    };
    html! {
        form class="look" method="post" action="/.cc/account" data-js="look" {
            input type="hidden" name="csrf" value=(csrf);
            input type="hidden" name="back" value="1";
            button class="btn btn--quiet look__button" type="button" aria-haspopup="menu" popovertarget="look-menu"
                aria-label=(ctx.tf("nav.look_button", &[("skin", skin_name)])) title=(ctx.t("nav.look")) {
                (icon("sparkle"))
                span class="look__name" aria-hidden="true" { (skin_name) }
                (icon_c("chevron-down", "look__caret"))
            }
            div class="menu look__menu" id="look-menu" role="menu" aria-label=(ctx.t("nav.look")) popover {
                div class="look__group" data-look="theme" role="group" aria-labelledby="look-theme" {
                    p class="look__heading" id="look-theme" { (ctx.t("account.theme")) }
                    @for (v, key, on) in themes { (radio("theme", v, ctx.t(key), on)) }
                }
                div class="look__group" data-look="glass" role="group" aria-labelledby="look-glass" {
                    p class="look__heading" id="look-glass" { (ctx.t("backgrounds.glass")) }
                    @for (v, key) in glasses { (radio("glass", v, ctx.t(key), ctx.glass == v)) }
                }
                @if ctx.skins.len() > 1 {
                    div class="look__group" data-look="skin" role="group" aria-labelledby="look-skin" {
                        p class="look__heading" id="look-skin" { (ctx.t("account.skin")) }
                        @for (k, label) in &ctx.skins { (radio("skin", k, label, *k == ctx.skin)) }
                    }
                }
                a class="menu__item look__more" role="menuitem" href="/.cc/account/backgrounds" {
                    (icon("image"))
                    span class="menu__text" { span class="menu__label" { (ctx.t("nav.look_background")) } }
                }
            }
        }
    }
}

/// The account button and its menu (provisional items until the design delivers the
/// account menu).
fn account_menu(ctx: &Ctx, name: &str, csrf: &str) -> Markup {
    let initial: String = name
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default();
    let item = |href: &str, icon_id: &str, label: &str| {
        html! {
            a class="menu__item" role="menuitem" href=(href) {
                (icon(icon_id))
                span class="menu__text" { span class="menu__label" { (label) } }
            }
        }
    };
    html! {
        button class="account" type="button" aria-haspopup="menu" popovertarget="account-menu"
            aria-label=(ctx.tf("common.signed_in_as", &[("name", name)])) {
            span class="account__avatar" aria-hidden="true" { (initial) }
            span class="account__name" aria-hidden="true" { (name) }
        }
        div class="menu account__menu" id="account-menu" role="menu" aria-label=(ctx.t("nav.account_menu")) popover {
            (item("/.cc/account", "user", ctx.t("nav.account")))
            // Shares and trash are in the sidebar (and the tab bar / the account page); the
            // admin pages have their own navigation in the sidebar (review Q14).
            @if ctx.admin {
                (item("/.cc/admin/dashboard", "shield", ctx.t("nav.admin")))
            }
            form class="account__sign-out" method="post" action="/.cc/logout" {
                input type="hidden" name="csrf" value=(csrf);
                button class="menu__item" type="submit" role="menuitem" {
                    (icon("x"))
                    span class="menu__text" { span class="menu__label" { (ctx.t("common.sign_out")) } }
                }
            }
        }
    }
}

fn tree(nodes: &[TreeNode]) -> Markup {
    html! {
        @for n in nodes {
            li class="tree__item" data-state=[(!n.children.is_empty()).then_some("open")] {
                a class="tree__link" href=(n.href) aria-current=[n.current] {
                    (icon("folder"))
                    (n.label)
                    @if let Some(tag) = &n.tag {
                        " " span class="tree__tag" { (tag) }
                    }
                }
                @if !n.children.is_empty() {
                    ul class="tree__children" data-js="tree-level" { (tree(&n.children)) }
                }
            }
        }
    }
}

fn sidenav(ctx: &Ctx, nav: &Nav) -> Markup {
    if let Some(page) = nav.admin {
        return admin_nav(ctx, page);
    }
    html! {
        nav class="sidenav" id="sidenav" aria-label=(ctx.t("nav.volumes")) {
            h2 class="sidenav__title" { (ctx.t("nav.volumes")) }
            ul class="tree" { (tree(&nav.tree)) }
            @if let Some(sp) = &nav.space {
                div class="space" {
                    p class="space__label" {
                        span class="space__vol" { (sp.volume) }
                        " "
                        span class="space__free" { (sp.free) }
                    }
                    svg class="bar" viewBox="0 0 100 6" preserveAspectRatio="none" role="img"
                        aria-label=(ctx.tf("nav.space_used", &[("percent", &sp.used_percent.to_string())])) {
                        rect class="bar__track" width="100" height="6" {}
                        rect class="bar__fill" width=(sp.used_percent) height="6" {}
                    }
                }
            }
            @if let Some(count) = nav.shares {
                ul class="sidenav__links" {
                    li {
                        a class="sidenav__link" href="/.cc/shares"
                            aria-current=[(nav.section == Section::Shares).then_some("page")] {
                            (icon("share"))
                            (ctx.t("nav.shares"))
                            @if count > 0 {
                                " " span class="sidenav__count" { (ctx.number(count as u64)) }
                            }
                        }
                    }
                    li {
                        a class="sidenav__link" href="/.cc/trash"
                            aria-current=[(nav.section == Section::Trash).then_some("page")] {
                            (icon("trash"))
                            (ctx.t("nav.trash"))
                        }
                    }
                }
            }
        }
    }
}

/// The sidebar of the admin pages (review Q14): every admin page, the current one marked,
/// and the way back to the libraries. Below 1024 px it is the drawer, like the tree.
fn admin_nav(ctx: &Ctx, page: AdminPage) -> Markup {
    html! {
        nav class="sidenav" id="sidenav" data-variant="admin" aria-label=(ctx.t("nav.admin")) {
            h2 class="sidenav__title" { (ctx.t("nav.admin")) }
            // The tree's items: each skin marks the current page in its own way.
            ul class="tree sidenav__admin" {
                @for p in AdminPage::ALL {
                    @let (href, icon_id, key) = p.link();
                    li class="tree__item" {
                        a class="tree__link" href=(href) aria-current=[(p == page).then_some("page")] {
                            (icon(icon_id))
                            (ctx.t(key))
                        }
                    }
                }
            }
            ul class="sidenav__links" {
                li {
                    a class="sidenav__link" href="/" {
                        (icon("chevron-left"))
                        (ctx.t("nav.admin_back"))
                    }
                }
            }
        }
    }
}

/// The phone's tab bar (review Q23): libraries, search, shares, account. The trash lives in
/// the account, so the account tab is the current one on the trash page. Search starts in
/// the page's library.
fn tabbar(ctx: &Ctx) -> Markup {
    let section = ctx.nav.as_ref().map(|n| match n.section {
        Section::Trash => Section::Account,
        s => s,
    });
    let search = match current_volume(ctx) {
        Some(v) => format!("/.cc/search?from=tab&vol={}", super::files::enc(v)),
        None => "/.cc/search?from=tab".to_string(),
    };
    let tabs = [
        ("/", "folder", "nav.volumes", Section::Files),
        (search.as_str(), "search", "nav.search_tab", Section::Search),
        ("/.cc/shares", "share", "nav.shares_tab", Section::Shares),
        ("/.cc/account", "user", "nav.account", Section::Account),
    ];
    html! {
        nav class="tabbar" aria-label=(ctx.t("nav.sections")) {
            @for (href, icon_id, key, s) in tabs {
                a class="tabbar__item" href=(href) aria-current=[(section == Some(s)).then_some("page")] {
                    (icon(icon_id))
                    span class="tabbar__label" { (ctx.t(key)) }
                }
            }
        }
    }
}

/// The backdrop block. `theme` (`light`, `dark` or None for the system's) picks the file
/// of a skin's own picture; with None the browser picks.
pub fn backdrop(b: &Backdrop, theme: Option<&str>) -> Markup {
    let state = if b.state.is_empty() { "none" } else { b.state };
    html! {
        div class="backdrop" data-state=(state) data-dim=(b.dim) data-blur=(b.blur) aria-hidden="true" {
            @match &b.pictures {
                Some(Pictures::Shapes([wide, square, tall])) => {
                    picture class="backdrop__picture" {
                        source media="(max-aspect-ratio: 2/3)" srcset=(tall);
                        source media="(max-aspect-ratio: 5/4)" srcset=(square);
                        img class="backdrop__img" src=(wide) alt="" decoding="async" fetchpriority="low";
                    }
                }
                Some(Pictures::Themed { dark, light }) => {
                    @let (src, source) = match (theme, light.as_deref()) {
                        (Some("light"), Some(l)) => (l, None),
                        (None, Some(l)) => (dark.as_str(), Some(l)),
                        _ => (dark.as_str(), None),
                    };
                    picture class="backdrop__picture" {
                        @if let Some(l) = source {
                            source media="(prefers-color-scheme: light)" srcset=(l);
                        }
                        img class="backdrop__img" src=(src) alt="" decoding="async" fetchpriority="low";
                    }
                }
                None => {}
            }
        }
    }
}

pub struct VolumeCard {
    pub name: String,
    pub href: String,
    pub used: Option<u64>,
    pub total: Option<u64>,
    pub free_text: Option<String>,
}

/// The owner's health line on the landing page: verdict and number of active alerts.
pub struct HealthLine {
    pub verdict: &'static str,
    pub alerts: usize,
}

/// i18n key of a dashboard verdict.
pub fn verdict_key(verdict: &str) -> &'static str {
    match verdict {
        "ok" => "dashboard.verdict_ok",
        "warning" => "dashboard.verdict_warning",
        "critical" => "dashboard.verdict_critical",
        _ => "dashboard.verdict_stale",
    }
}

pub fn landing(ctx: &Ctx, cards: &[VolumeCard], health: Option<HealthLine>) -> Markup {
    let title = if ctx.signed_in {
        ctx.t("landing.title")
    } else {
        ctx.t("landing.public_title")
    };
    layout(
        ctx,
        title,
        html! {
            h1 class="landing__title" { (title) }
            @if let Some(h) = &health {
                p class="health-line" data-state=(h.verdict) {
                    a href="/.cc/admin/dashboard" {
                        (ctx.t(verdict_key(h.verdict)))
                    }
                    @if h.alerts > 0 {
                        " · " (ctx.tn("dashboard.active_count", h.alerts as u64))
                    }
                }
            }
            @if cards.is_empty() {
                p class="landing__empty" {
                    (if ctx.signed_in { ctx.t("landing.none") } else { ctx.t("landing.none_public") })
                }
            } @else {
                ul class="volume-list" {
                    @for c in cards {
                        li class="volume-list__item" {
                            a class="volume-list__link" href=(c.href) {
                                span class="volume-list__name" { (icon("drive")) (c.name) }
                                @if let (Some(used), Some(total), Some(free)) = (c.used, c.total, &c.free_text) {
                                    @let percent = (used.saturating_mul(100) / total.max(1)).min(100);
                                    // The design's bar (as in the sidebar), not a <meter>: browsers
                                    // draw that in their own colours over every skin.
                                    svg class="bar volume-list__bar" viewBox="0 0 100 6" preserveAspectRatio="none"
                                        role="img" aria-label=(ctx.tf("nav.space_used", &[("percent", &percent.to_string())])) {
                                        rect class="bar__track" width="100" height="6" {}
                                        rect class="bar__fill" width=(percent) height="6" {}
                                    }
                                    span class="volume-list__free" { (free) }
                                }
                            }
                        }
                    }
                }
            }
        },
    )
}

pub struct Crumb {
    pub label: String,
    pub href: String,
}

pub struct Row {
    /// The row's `id` (`row-<n>` on its page): the viewer's close link returns to it.
    pub id: String,
    pub name: String,
    pub href: String,
    pub is_dir: bool,
    /// Bytes (files); folders: 0.
    pub bytes: u64,
    /// Size column: the file size, or a folder's item count.
    pub size: String,
    /// Phone line under the name: size or item count, and the date.
    pub meta: String,
    pub modified: String,
    /// For `<time datetime>`.
    pub modified_iso: String,
    /// The item has a share that is not revoked or expired: the badge's tooltip.
    pub shared: Option<String>,
    /// Where to create a share of it.
    pub share_href: Option<String>,
    /// Icon family (`data-type`).
    pub ftype: &'static str,
    /// Grid thumbnail, for files that have one.
    pub thumb: Option<String>,
    /// Files: direct download.
    pub download_href: Option<String>,
}

/// What a share's pages say about it: what is shared, by whom, until when.
pub struct ShareHead {
    pub name: String,
    pub by: String,
    pub note: Option<String>,
    pub until: Option<String>,
}

/// "Shared by anna · available until 13.12.2026, 21:28": one muted line under the title.
pub fn share_line(ctx: &Ctx, h: &ShareHead) -> Markup {
    let text = match &h.until {
        Some(until) => ctx.tf("share.shared_until", &[("name", &h.by), ("date", until)]),
        None => ctx.tf("share.shared_by", &[("name", &h.by)]),
    };
    html! { p class="share-line" { (text) } }
}

/// The creator's note for the people the link went to.
pub fn share_note(h: &ShareHead) -> Markup {
    html! {
        @if let Some(note) = &h.note {
            p class="banner share-note" data-state="note" { (note) }
        }
    }
}

/// Top of a share page that is not a folder (one file, the upload page): the name as the
/// page title, the line, the note.
pub fn share_head(ctx: &Ctx, h: &ShareHead) -> Markup {
    html! {
        header class="share-head" {
            h1 class="share-head__name" { (h.name) }
            (share_line(ctx, h))
        }
        (share_note(h))
    }
}

/// A share folder's primary action: everything in it as one zip (a plain link).
pub struct DownloadAll {
    pub href: String,
    /// "Download all", or "Download folder" below the share's top.
    pub label: String,
    /// "(979 kB)": the folder's whole size when the server had it at hand; else the page
    /// script asks for it (`?du`).
    pub size: Option<String>,
}

pub struct ListingView {
    pub title: String,
    pub crumbs: Vec<Crumb>,
    /// "14 items, 296.7 MB".
    pub summary: String,
    /// Screen readers: what the table shows and how it is sorted.
    pub caption: String,
    pub read_only: bool,
    pub rows: Vec<Row>,
    pub page: usize,
    pub pages: usize,
    pub prev_href: Option<String>,
    pub next_href: Option<String>,
    /// Sort links for name, size, modified.
    pub sort_hrefs: [String; 3],
    /// The sorted column (0 name, 1 size, 2 modified) and whether it is descending.
    pub sorted: (usize, bool),
    /// This folder's address (zip and tree go here).
    pub folder_href: String,
    /// Free download slots of this visitor: `/.cc/dl-slots`, or the share's.
    pub slots_href: String,
    /// The View menu: sort by name, size, modified (each keeps the direction), and
    /// ascending, descending (each keeps the column).
    pub menu_sort_hrefs: [String; 3],
    pub order_hrefs: [String; 2],
    /// The admin's link that shows or hides hidden files (in the View menu).
    pub hidden_href: Option<String>,
    pub showing_hidden: bool,
    /// Where the folder's forms post to.
    pub post_href: String,
    /// CSRF token for the folder's change forms (a session's or a public uploader's).
    pub form_csrf: Option<String>,
    pub can_write: bool,
    pub can_delete: bool,
    /// Rename and move items of this folder (`m`).
    pub can_move: bool,
    /// Signed in: the volume for rename, move, copy and the clipboard (`web/ops.rs`).
    pub ops_vol: Option<String>,
    /// Present when the visitor may upload here (needs JS).
    pub upload: Option<UploadUi>,
    /// Days until deleted items are purged (0 = kept).
    pub trash_days: u32,
    /// Set on share pages.
    pub share: Option<ShareHead>,
    /// Signed in and allowed to share here: `/.cc/shares/new?vol=…&path=` (the item's path
    /// relative to the volume follows).
    pub share_base: Option<String>,
    /// This folder relative to its volume (for share links of its items).
    pub dir: String,
    /// Why nothing here can be shared.
    pub share_blocked: Option<String>,
    /// Anonymous visitors: public uploads are open, enter the password here.
    pub public_upload_href: Option<String>,
    /// The filter field (a share's folder has it only when it is long enough to need one).
    pub filter: bool,
    /// Share folders that hold something: the "Download all" button.
    pub download_all: Option<DownloadAll>,
    /// `list` or `grid`.
    pub layout: &'static str,
    /// Links to the list and the grid layout.
    pub layout_hrefs: [String; 2],
}

/// What the upload script needs to know about the folder.
pub struct UploadUi {
    pub volume: String,
    /// Folder path relative to the volume (or the share).
    pub dir: String,
    pub parallel: u32,
    pub csrf: String,
    /// Base of the upload API: `/.cc`, or `/s/<id>/.cc` for share visitors.
    pub api: String,
    /// Shown when uploads have a size limit.
    pub limit: Option<String>,
}

/// The upload tray and the name-clash dialog. `upload.js` fills them in; the strings it
/// shows come from `data-t-*` attributes, so all copy stays in the catalogs. The two file
/// inputs stay hidden: `upload_button` picks through them.
pub fn upload_ui(ctx: &Ctx, u: &UploadUi) -> Markup {
    html! {
        div class="upload" data-js="upload" hidden
            data-vol=(u.volume) data-dir=(u.dir) data-csrf=(u.csrf) data-parallel=(u.parallel)
            data-api=(u.api)
            data-t-queued=(ctx.t("upload.state_queued"))
            data-t-uploading=(ctx.t("upload.state_uploading"))
            data-t-done=(ctx.t("upload.state_done"))
            data-t-failed=(ctx.t("upload.state_failed"))
            data-t-skipped=(ctx.t("upload.state_skipped"))
            data-t-clash=(ctx.t("upload.state_clash"))
            data-t-saved-as=(ctx.t("upload.saved_as"))
            data-t-reload=(ctx.t("upload.reload"))
            data-t-progress=(ctx.t("upload.progress")) data-t-rate=(ctx.t("upload.rate"))
            data-t-left=(ctx.t("upload.left"))
            data-t-uploaded-one=(ctx.t("upload.uploaded_one"))
            data-t-uploaded-other=(ctx.t("upload.uploaded_other"))
            data-t-unfinished=(ctx.t("upload.unfinished")) data-t-discard=(ctx.t("upload.discard"))
            data-decimal=(ctx.t("format.decimal")) {
            input type="file" multiple data-js="upload-files";
            input type="file" webkitdirectory multiple data-js="upload-folder";
        }
        section class="upload-tray" data-js="upload-tray" data-state="idle" hidden
            aria-labelledby="upload-tray-title" {
            h2 class="upload-tray__title" id="upload-tray-title" { (ctx.t("upload.tray_title")) }
            p class="upload-tray__summary" data-js="upload-summary" role="status" {}
            ul class="upload-tray__list" data-js="upload-list" {}
        }
        dialog class="name-clash" data-js="name-clash" aria-labelledby="name-clash-title" {
            form class="name-clash__form" method="dialog" {
                h2 class="name-clash__title" id="name-clash-title" data-js="clash-title" {}
                p class="name-clash__existing" data-js="clash-existing" {}
                p class="name-clash__new" data-js="clash-new" {}
                div class="name-clash__actions" {
                    button class="name-clash__keep" type="submit" value="rename" autofocus { (ctx.t("upload.keep_both")) }
                    button class="name-clash__replace" type="submit" value="replace" data-js="clash-replace" { (ctx.t("upload.replace")) }
                    button class="name-clash__skip" type="submit" value="skip" { (ctx.t("upload.skip")) }
                }
                label class="name-clash__all" data-js="clash-all-label" {
                    input type="checkbox" data-js="clash-all";
                    " " span data-js="clash-all-text" data-t=(ctx.t("upload.apply_all")) {}
                }
            }
        }
    }
}

/// "Upload ▾" (review Q28): a split button. The main part picks files (also the `u` key),
/// the arrow opens a menu with Files and Folder (the size limit, if any, under Files) and a
/// reminder that dropping onto the page works as well.
/// Phones (< 720 px) get the main part only: their browsers pick folders poorly. Uploads
/// need the script; it unhides the arrow, so a page without script never opens a menu
/// whose items do nothing (the main part shows as it always did).
/// `class`: the main part's classes (with or without `btn--primary`).
pub fn upload_button(ctx: &Ctx, u: &UploadUi, class: &str) -> Markup {
    let primary = class.split(' ').any(|c| c == "btn--primary");
    let toggle = if primary {
        "btn btn--primary dl__toggle upsplit__toggle"
    } else {
        "btn dl__toggle upsplit__toggle"
    };
    let label = ctx.t("browser.upload_choose");
    html! {
        div class="dl upsplit" data-js="menu-anchor" {
            button class={ (class) " upsplit__main" } type="button" data-js="upload-pick" {
                (icon("upload"))
                span class="btn__label" { (ctx.t("browser.upload")) }
            }
            button class=(toggle) type="button" aria-haspopup="menu" popovertarget="upload-menu"
                aria-label=(label) title=(label) data-js="upload-toggle" hidden {
                (icon_c("chevron-down", "dl__caret"))
            }
            div class="menu upsplit__menu" id="upload-menu" role="menu" aria-label=(label) popover {
                button class="menu__item" type="button" role="menuitem" data-js="upload-pick-files" {
                    (icon("file"))
                    span class="menu__text" {
                        span class="menu__label" { (ctx.t("browser.upload_files")) }
                        span class="menu__hint" {
                            (u.limit.as_deref().unwrap_or(ctx.t("browser.upload_files_hint")))
                        }
                    }
                }
                button class="menu__item" type="button" role="menuitem" data-js="upload-pick-folder" {
                    (icon("folder"))
                    span class="menu__text" {
                        span class="menu__label" { (ctx.t("browser.upload_folder")) }
                        span class="menu__hint" { (ctx.t("browser.upload_folder_hint")) }
                    }
                }
                // Pointer users only: the menu's items are what assistive technology needs.
                p class="upsplit__note" aria-hidden="true" { (ctx.t("browser.drop_hint")) }
            }
        }
    }
}

/// Sprite id of a file-type icon (`data-type` values from `fs::filetype`).
pub fn type_icon(ftype: &str) -> &'static str {
    match ftype {
        "folder" => "folder",
        "image" => "image",
        "video" => "video",
        "audio" => "audio",
        "pdf" => "pdf",
        "text" => "text",
        "doc" => "doc",
        "sheet" => "sheet",
        "archive" => "archive",
        "code" => "code",
        "model" => "model",
        "gcode" => "gcode",
        "vector" => "vector",
        "disk" => "disk",
        _ => "file",
    }
}

/// File-type icon tile.
pub fn file_icon(ftype: &str) -> Markup {
    html! { span class="ficon" data-type=(ftype) { (icon(type_icon(ftype))) } }
}

/// Which button opens the folder's download menu.
#[derive(Clone, Copy, PartialEq)]
enum DlToggle {
    /// "Download folder ▾" in the action bar.
    Bar,
    /// The icon in the title row (phones).
    Phone,
    /// The arrow next to a share's "Download all": the other ways to download.
    More,
}

/// The download menu: save to a folder, separately, or as one zip (`dl-save` and `dl-each`
/// need the page script, which unhides them). `zip` is a plain GET form, so the zip works
/// without JS.
fn download_menu(ctx: &Ctx, id: &str, v: &ListingView, toggle: DlToggle) -> Markup {
    let label = match toggle {
        DlToggle::More => ctx.t("share.download_more"),
        _ => ctx.t("browser.dl_folder"),
    };
    let zip_name = format!("{}.zip", v.title);
    html! {
        @match toggle {
            DlToggle::Phone => {
                button class="btn btn--icon dl__toggle" type="button" aria-haspopup="menu" popovertarget=(id)
                    aria-label=(label) data-js="dl-toggle" {
                    (icon("download"))
                }
            }
            DlToggle::Bar => {
                button class="btn btn--quiet dl__toggle" type="button" aria-haspopup="menu" popovertarget=(id)
                    aria-label=(label) data-js="dl-toggle" {
                    (icon("download"))
                    span class="btn__label" aria-hidden="true" { (label) }
                    (icon_c("chevron-down", "dl__caret"))
                }
            }
            DlToggle::More => {
                button class="btn dl__toggle share-dl__toggle" type="button" aria-haspopup="menu" popovertarget=(id)
                    aria-label=(label) title=(label) data-js="dl-toggle" {
                    (icon_c("chevron-down", "dl__caret"))
                }
            }
        }
        div class="menu dl__menu" id=(id) role="menu" aria-label=(label) popover data-scope="folder" {
            (menu_button("dl-save", "folder", ctx.t("browser.dl_save"), ctx.t("browser.dl_save_hint"), true))
            (menu_button("dl-each", "download", ctx.t("browser.dl_each"), ctx.t("browser.dl_each_hint_folder"), true))
            form class="dl__form" method="get" action=(v.folder_href) {
                input type="hidden" name="zip" value="";
                @if v.showing_hidden {
                    input type="hidden" name="hidden" value="1";
                }
                button class="menu__item" type="submit" role="menuitem" data-js="dl-zip" {
                    (icon("zip"))
                    span class="menu__text" {
                        span class="menu__label" { (ctx.t("browser.dl_zip")) }
                        span class="menu__hint" { (zip_name) }
                    }
                }
            }
        }
    }
}

/// The two layouts: value, label key, icon (the title row's toggle and the View menu).
const LAYOUTS: [(&str, &str, &str); 2] = [
    ("list", "browser.layout_list", "list"),
    ("grid", "browser.layout_grid", "grid"),
];

/// The View menu (review Q29): list or grid, the sort column, the direction and, for
/// admins, the hidden files. Every entry is a link and the menu is a native popover, so
/// it opens and works without script (the script only places it next to its button).
/// Below 1024 px it stands in for the list/grid toggle, and on phones for the column
/// headers too; from 1024 px the toggle and the headers stay, and the stylesheet hides the
/// menu's layout group there.
fn view_menu(ctx: &Ctx, v: &ListingView) -> Markup {
    let label = ctx.t("browser.view");
    let item = |href: &str, role: &str, on: bool, text: &str| {
        html! {
            a class="menu__item viewmenu__item" role=(role) href=(href) aria-checked=(on) {
                @if on { (icon("check")) } @else { span class="viewmenu__blank" aria-hidden="true" {} }
                span class="menu__text" { span class="menu__label" { (text) } }
            }
        }
    };
    let columns = [
        "browser.col_name",
        "browser.col_size",
        "browser.col_modified",
    ];
    let orders = ["browser.ascending", "browser.descending"];
    html! {
        button class="btn viewmenu__toggle" type="button" aria-haspopup="menu" popovertarget="view-menu"
            aria-label=(label) {
            (icon("sort"))
            span class="btn__label viewmenu__label" aria-hidden="true" { (label) }
        }
        div class="menu viewmenu" id="view-menu" role="menu" aria-label=(label) popover {
            div class="viewmenu__group" data-group="layout" role="group" aria-labelledby="view-layout" {
                p class="viewmenu__heading" id="view-layout" { (ctx.t("browser.layout")) }
                @for (i, (name, key, _)) in LAYOUTS.iter().enumerate() {
                    (item(&v.layout_hrefs[i], "menuitemradio", *name == v.layout, ctx.t(key)))
                }
            }
            div class="viewmenu__group" data-group="sort" role="group" aria-labelledby="view-sort" {
                p class="viewmenu__heading" id="view-sort" { (ctx.t("browser.sort_by")) }
                @for (i, key) in columns.iter().enumerate() {
                    (item(&v.menu_sort_hrefs[i], "menuitemradio", v.sorted.0 == i, ctx.t(key)))
                }
            }
            div class="viewmenu__group" data-group="order" role="group" aria-labelledby="view-order" {
                p class="viewmenu__heading" id="view-order" { (ctx.t("browser.order")) }
                @for (i, key) in orders.iter().enumerate() {
                    (item(&v.order_hrefs[i], "menuitemradio", v.sorted.1 == (i == 1), ctx.t(key)))
                }
            }
            @if let Some(href) = &v.hidden_href {
                div class="viewmenu__group" data-group="hidden" {
                    (item(href, "menuitemcheckbox", v.showing_hidden, ctx.t("browser.show_hidden")))
                }
            }
        }
    }
}

fn menu_button(js: &str, icon_id: &str, label: &str, hint: &str, hidden: bool) -> Markup {
    html! {
        button class="menu__item" type="button" role="menuitem" data-js=(js) hidden[hidden] {
            (icon(icon_id))
            span class="menu__text" {
                span class="menu__label" { (label) }
                span class="menu__hint" data-js="hint" { (hint) }
            }
        }
    }
}

/// The folder browser (`proto/browser.html`): title row with filter, download and view
/// toggle; the action bar; the file table; the status bar with the selection's actions.
/// The selection posts through the `sel` form (zip, delete); the page script runs it.
pub fn listing(ctx: &Ctx, v: &ListingView) -> Markup {
    let ctx = &Ctx {
        scripts: {
            let mut s = ctx.scripts.clone();
            s.push("browser.js");
            s.push("download.js");
            if v.ops_vol.is_some() {
                s.push("ops.js");
            }
            if v.share_base.is_some() {
                s.push("copy.js");
                s.push("share.js");
            }
            s.push("keys.js");
            s
        },
        ..ctx.clone()
    };
    let keys = ctx.keys != "off";
    let cols = [
        ("browser.col_name", "files__name"),
        ("browser.col_size", "files__size"),
        ("browser.col_modified", "files__date"),
    ];
    let trash_note = if v.trash_days == 0 {
        ctx.t("browser.trash_note_kept").to_string()
    } else {
        ctx.tn("browser.trash_note", u64::from(v.trash_days))
    };
    // Upload, new folder or paste: what the action bar holds besides the folder download.
    // Without any of them the bar has nothing to show on phones, where the download sits
    // in the title row, so the stylesheet takes the bar away there.
    let folder_actions = v.upload.is_some()
        || v.public_upload_href.is_some()
        || (v.can_write && (v.form_csrf.is_some() || v.ops_vol.is_some()));
    // Share folders: the download is the page's primary button ("Download all") with the
    // menu next to it, so the action bar and the title row carry no second one, and the
    // bar shows only for visitors who may upload. One primary button per page: Upload
    // steps back while "Download all" is there.
    let share = v.share.is_some();
    let upload_class = if v.download_all.is_some() {
        "btn actionbar__upload"
    } else {
        "btn btn--primary actionbar__upload"
    };
    // The view toggle alone in the title row's tools: on phones it sits next to the title.
    let tools_state = (share && !v.filter).then_some("view-only");
    let main = html! {
        main class="browser" id="main" data-view=(v.layout) data-js="browser"
            data-share=[v.share_base.as_deref()] data-dir=(v.dir)
            data-t-selected=(ctx.t("browser.selected"))
            data-t-items-one=(ctx.t("browser.items_one")) data-t-items-other=(ctx.t("browser.items_other"))
            data-t-delete-one=(ctx.t("browser.delete_title_one"))
            data-t-delete-other=(ctx.t("browser.delete_title_other"))
            data-t-delete-name=(ctx.t("browser.delete_title_name"))
            data-t-dl-file=(ctx.t("browser.download")) data-t-dl-folder=(ctx.t("browser.dl_zip"))
            data-t-select=(ctx.t("browser.select")) data-t-share=(ctx.t("browser.share")) data-t-delete=(ctx.t("browser.delete"))
            data-decimal=(ctx.t("format.decimal")) data-t-failed=(ctx.t("ops.failed"))
            data-slots=(v.slots_href) data-folder=(v.title) data-hidden=[v.showing_hidden.then_some("1")]
            data-t-each-one=(ctx.t("browser.dl_each_hint_one")) data-t-each-other=(ctx.t("browser.dl_each_hint_other"))
            data-t-many=(ctx.t("browser.dl_many_title"))
            data-t-queue-count=(ctx.t("browser.queue_count")) data-t-queue-started=(ctx.t("browser.queue_started"))
            data-t-queue-saved=(ctx.t("browser.queue_saved")) data-t-queue-stop=(ctx.t("browser.queue_stop"))
            data-t-queue-close=(ctx.t("browser.queue_close")) data-t-save-done=(ctx.t("browser.save_done"))
            data-t-save-failed=(ctx.t("browser.save_failed")) data-t-save-denied=(ctx.t("browser.save_denied"))
            data-t-list-failed=(ctx.t("browser.list_failed"))
            data-vol=[v.ops_vol.as_deref()] data-csrf=[v.ops_vol.as_ref().and(v.form_csrf.as_deref())]
            data-can-write=[v.can_write.then_some("1")] data-can-move=[v.can_move.then_some("1")]
            data-t-paste-one=(ctx.t("browser.paste_label_one")) data-t-paste-other=(ctx.t("browser.paste_label_other"))
            data-t-clip-copy=(ctx.t("browser.clip_clear_copy")) data-t-clip-cut=(ctx.t("browser.clip_clear_cut"))
            data-t-move-one=(ctx.t("browser.move_title_one")) data-t-move-other=(ctx.t("browser.move_title_other"))
            data-t-copy-one=(ctx.t("browser.copy_title_one")) data-t-copy-other=(ctx.t("browser.copy_title_other"))
            data-t-move-here=(ctx.t("browser.move_here")) data-t-copy-here=(ctx.t("browser.copy_here"))
            data-t-volumes=(ctx.t("browser.picker_volumes")) data-t-picker-empty=(ctx.t("browser.picker_empty"))
            data-t-moved=(ctx.t("browser.queue_moved")) data-t-copied=(ctx.t("browser.queue_copied"))
            data-t-rename=(ctx.t("browser.rename")) data-t-move=(ctx.t("browser.move")) data-t-copy=(ctx.t("browser.copy")) {
            div class="browser__pane" {
                // A share says nothing about what its visitor can't do; its creator's note
                // follows the title.
                @if v.read_only && !share {
                    p class="banner" data-state="read-only" { (ctx.t("browser.read_only")) }
                }
                div class="browser__head" {
                    div class="browser__heading" {
                        h1 class="browser__title" { (v.title) }
                        @if let Some(h) = &v.share {
                            (share_line(ctx, h))
                        }
                        p class="browser__summary" { (v.summary) }
                    }
                    div class="browser__tools" data-state=[tools_state] {
                        // Accounts filter (and search) in the app bar; on phones the same
                        // field stands here instead.
                        @if ctx.csrf.is_some() && !share {
                            (find_field(ctx, "title"))
                        } @else if v.filter {
                            label class="filter" {
                                (icon("filter"))
                                span class="vh" { (ctx.t("browser.filter")) }
                                input class="filter__input" type="search" placeholder=(ctx.t("browser.filter_placeholder"))
                                    data-js="filter" autocomplete="off";
                                @if keys {
                                    kbd class="filter__key" { "/" }
                                }
                            }
                        }
                        @if !share {
                            div class="dl browser__download" { (download_menu(ctx, "dl-folder-m", v, DlToggle::Phone)) }
                        }
                        div class="seg browser__layout" role="group" aria-label=(ctx.t("browser.layout")) {
                            @for (i, (name, key, icon_id)) in LAYOUTS.iter().enumerate() {
                                a class="seg__item btn btn--icon" href=(v.layout_hrefs[i]) aria-label=(ctx.t(key))
                                    aria-current=[(*name == v.layout).then_some("true")] { (icon(icon_id)) }
                            }
                        }
                        (view_menu(ctx, v))
                    }
                }
                // The note greets at the share's top (no crumbs there), not in every folder.
                @if let Some(h) = v.share.as_ref().filter(|_| v.crumbs.is_empty()) {
                    (share_note(h))
                }
                @if let Some(d) = &v.download_all {
                    div class="share-dl" {
                        a class="btn btn--primary share-dl__all" href=(d.href) {
                            (icon("download"))
                            span class="btn__label" {
                                (d.label)
                                " "
                                span class="share-dl__size" data-js="dl-all-size"
                                    data-t=(ctx.t("share.download_size")) { (d.size.as_deref().unwrap_or("")) }
                            }
                        }
                        div class="dl share-dl__more" { (download_menu(ctx, "dl-folder", v, DlToggle::More)) }
                    }
                }
                @if !share || folder_actions {
                div class="actionbar" role="toolbar" aria-label=(ctx.t("browser.folder_actions"))
                    data-state=[(!folder_actions).then_some("download-only")] {
                    @if let Some(u) = &v.upload {
                        (upload_button(ctx, u, upload_class))
                    } @else if let Some(href) = &v.public_upload_href {
                        a class="btn btn--primary actionbar__upload" href=(href) {
                            (icon("upload"))
                            span class="btn__label" { (ctx.t("browser.public_upload")) }
                        }
                    }
                    @if v.can_write && v.form_csrf.is_some() {
                        button class="btn actionbar__newfolder" type="button" data-js="new-folder"
                            aria-label=(ctx.t("browser.folder_name")) {
                            (icon("folder-plus"))
                            span class="btn__label" aria-hidden="true" { (ctx.t("browser.folder_name")) }
                        }
                    }
                    @if v.ops_vol.is_some() && v.can_write {
                        span class="actionbar__paste" data-js="paste" hidden {
                            button class="btn" type="button" data-js="paste-go" {
                                (icon("clipboard"))
                                span class="btn__label" aria-hidden="true" {
                                    strong data-js="paste-count" {}
                                    span class="actionbar__verb" { " " (ctx.t("browser.paste_verb")) }
                                }
                            }
                            button class="btn btn--icon" type="button" data-js="clip-clear" { (icon("x")) }
                        }
                    }
                    @if !share {
                        div class="dl actionbar__download" { (download_menu(ctx, "dl-folder", v, DlToggle::Bar)) }
                    }
                }
                }
                @if let Some(reason) = &v.share_blocked {
                    p class="banner" data-state="share-unavailable" { (reason) }
                }
                @if let Some(u) = &v.upload {
                    (upload_ui(ctx, u))
                }
                @if v.rows.is_empty() {
                    p class="browser__empty" { (ctx.t("browser.empty")) }
                } @else {
                    table class="files" data-js="files" {
                        caption class="vh" { (v.caption) }
                        thead {
                            tr class="files__head" {
                                th class="files__check" scope="col" {
                                    input type="checkbox" aria-label=(ctx.t("browser.select_all")) data-js="select-all";
                                }
                                th class="files__icon" scope="col" { span class="vh" { (ctx.t("browser.col_type")) } }
                                @for (i, (key, class)) in cols.iter().enumerate() {
                                    @let sorted = v.sorted.0 == i;
                                    th class=(class) scope="col"
                                        aria-sort=[sorted.then_some(if v.sorted.1 { "descending" } else { "ascending" })] {
                                        a class="files__sort" href=(v.sort_hrefs[i]) {
                                            (ctx.t(key))
                                            @if sorted {
                                                " " (icon(if v.sorted.1 { "chevron-down" } else { "arrow-up" }))
                                            }
                                        }
                                    }
                                }
                                th class="files__menu" scope="col" { span class="vh" { (ctx.t("browser.col_actions")) } }
                            }
                        }
                        tbody {
                            @for r in &v.rows {
                                (file_row(ctx, r))
                            }
                        }
                    }
                }
                @if v.pages > 1 {
                    nav class="pager" {
                        @if let Some(h) = &v.prev_href {
                            a class="pager__prev" rel="prev" href=(h) { (ctx.t("browser.page_prev")) }
                        }
                        span class="pager__status" {
                            (ctx.tf("browser.page_of", &[("page", &v.page.to_string()), ("pages", &v.pages.to_string())]))
                        }
                        @if let Some(h) = &v.next_href {
                            a class="pager__next" rel="next" href=(h) { (ctx.t("browser.page_next")) }
                        }
                    }
                }
            }
            footer class="status" data-state="idle" data-js="status" {
                div class="status__group status__group--idle" {
                    span class="status__item" { (v.summary) }
                    @if keys {
                        span class="status__item status__item--keys" { kbd { "?" } " " (ctx.t("browser.shortcuts")) }
                    }
                }
                div class="status__group status__group--select" role="toolbar" aria-label=(ctx.t("browser.selection")) {
                    p class="status__count" {
                        strong data-js="sel-count" { "0" }
                        " "
                        span { (ctx.t("browser.selected")) span class="status__size" data-js="sel-size" {} }
                    }
                    div class="status__actions" {
                        div class="dl" {
                            button class="btn dl__toggle" type="button" aria-haspopup="menu" popovertarget="dl-sel" data-js="dl-toggle" {
                                (icon("download"))
                                span class="btn__label" {
                                    span class="lbl-long" { (ctx.t("browser.dl_toggle")) }
                                    span class="lbl-short" { (ctx.t("browser.dl_toggle_short")) }
                                }
                                (icon_c("chevron-down", "dl__caret"))
                            }
                            div class="menu dl__menu" id="dl-sel" role="menu" aria-label=(ctx.t("browser.dl_selection")) popover data-scope="selection" {
                                (menu_button("dl-save", "folder", ctx.t("browser.dl_save"), ctx.t("browser.dl_save_hint"), true))
                                (menu_button("dl-each", "download", ctx.t("browser.dl_each"), "", true))
                                (menu_button("dl-zip", "zip", ctx.t("browser.dl_zip"), "", false))
                            }
                        }
                        @if v.ops_vol.is_some() && v.can_move {
                            button class="btn" type="button" data-js="move" {
                                (icon("move"))
                                span class="btn__label" { (ctx.t("browser.move")) }
                            }
                        }
                        @if v.ops_vol.is_some() {
                            button class="btn status__overflow" type="button" data-js="copy" {
                                (icon("copy"))
                                span class="btn__label" { (ctx.t("browser.copy")) }
                            }
                        }
                        @if v.ops_vol.is_some() && v.can_move {
                            button class="btn status__overflow" type="button" data-js="rename" hidden {
                                (icon("rename"))
                                span class="btn__label" { (ctx.t("browser.rename")) }
                            }
                        }
                        // One item: the share dialog. Several: the button stays, refused
                        // with the hint (review Q39): aria-disabled, so it still takes a tap
                        // and shows why.
                        @if v.share_base.is_some() {
                            button class="btn status__share" type="button" data-js="share" {
                                (icon("share"))
                                span class="btn__label" { (ctx.t("browser.share")) }
                            }
                        }
                        @if v.ops_vol.is_some() {
                            button class="btn status__more" type="button" aria-haspopup="menu" popovertarget="sel-more" {
                                (icon("more"))
                                span class="btn__label" { (ctx.t("browser.more")) }
                            }
                            div class="menu" id="sel-more" role="menu" aria-label=(ctx.t("browser.more")) popover {
                                button class="menu__item" type="button" role="menuitem" data-js="copy" {
                                    (icon("copy"))
                                    span class="menu__text" { span class="menu__label" { (ctx.t("browser.copy")) } }
                                }
                                @if v.can_move {
                                    button class="menu__item" type="button" role="menuitem" data-js="rename" {
                                        (icon("rename"))
                                        span class="menu__text" { span class="menu__label" { (ctx.t("browser.rename")) } }
                                    }
                                }
                            }
                        }
                        // Last and set apart (review Q22).
                        @if v.can_delete {
                            button class="btn btn--danger status__delete" type="button" data-js="delete" {
                                (icon("trash"))
                                span class="btn__label" { (ctx.t("browser.delete")) }
                            }
                        }
                    }
                    button class="btn btn--icon status__close" type="button" data-js="sel-clear"
                        aria-label=(ctx.t("browser.clear_selection")) { (icon("x")) }
                }
                @if v.share_base.is_some() {
                    // The disabled Share's description, shown for a moment when it is tapped.
                    p class="status__hint" id="share-multi-hint" role="status" data-js="share-hint"
                        data-t=(ctx.t("browser.share_multi")) hidden { (ctx.t("browser.share_multi")) }
                }
            }
            form id="sel" method="post" action=(v.post_href) hidden data-js="sel-form" {
                @if let Some(csrf) = &v.form_csrf {
                    input type="hidden" name="csrf" value=(csrf);
                }
                @if v.showing_hidden {
                    input type="hidden" name="hidden" value="1";
                }
                input type="hidden" name="op" value="zip" data-js="sel-op";
            }
            div class="menu" id="row-menu" role="menu" popover data-js="row-menu" {}
            @if v.can_write && v.form_csrf.is_some() {
                dialog class="dialog" data-js="new-folder-dialog" aria-labelledby="new-folder-title" {
                    form class="dialog__form" method="post" action=(v.post_href) {
                        h2 class="dialog__title" id="new-folder-title" { (ctx.t("browser.folder_name")) }
                        @if let Some(csrf) = &v.form_csrf {
                            input type="hidden" name="csrf" value=(csrf);
                        }
                        input type="hidden" name="op" value="mkdir";
                        div class="field" data-js="new-folder-field" {
                            label class="field__label" for="new-folder-name" { (ctx.t("browser.folder_name_label")) }
                            div class="field__control" {
                                input class="field__input" id="new-folder-name" type="text" name="name" required
                                    maxlength="255" autocomplete="off" aria-describedby="new-folder-error";
                            }
                            p class="field__error" id="new-folder-error" data-js="new-folder-error" role="alert" {}
                        }
                        div class="dialog__actions" {
                            button class="btn" type="button" data-js="dialog-cancel" { (ctx.t("common.cancel")) }
                            button class="btn btn--primary" type="submit" { (ctx.t("browser.create_folder")) }
                        }
                    }
                }
            }
            dialog class="dialog" data-js="dl-many-dialog" aria-labelledby="dl-many-title" {
                form class="dialog__form" method="dialog" {
                    h2 class="dialog__title" id="dl-many-title" data-js="dl-many-title" {}
                    p class="dialog__text" { (ctx.t("browser.dl_many_text")) }
                    div class="dialog__actions" {
                        button class="btn" type="submit" value="cancel" { (ctx.t("common.cancel")) }
                        button class="btn btn--primary" type="submit" value="go" autofocus { (ctx.t("browser.dl_many_go")) }
                    }
                }
            }
            @if v.ops_vol.is_some() {
                (ops_dialogs(ctx))
            }
            @if let (Some(_), Some(csrf)) = (&v.share_base, ctx.csrf) {
                (super::share_views::share_dialog(ctx, csrf))
                // The badge a row gets once the dialog has shared it.
                template data-js="share-badge" {
                    span class="sharebadge" {
                        (icon("share"))
                        span class="sharebadge__label" { (ctx.t("browser.shared")) }
                    }
                }
            }
            @if ctx.keys != "off" {
                (keys_help(ctx))
            }
            @if v.can_delete {
                dialog class="dialog" data-js="delete-dialog" aria-labelledby="delete-title" {
                    form class="dialog__form" method="dialog" {
                        h2 class="dialog__title" id="delete-title" data-js="delete-title" {}
                        p class="dialog__text" { (trash_note) }
                        div class="dialog__actions" {
                            button class="btn" type="submit" value="cancel" { (ctx.t("common.cancel")) }
                            button class="btn btn--danger" type="submit" value="delete" autofocus { (ctx.t("browser.delete")) }
                        }
                    }
                }
            }
        }
    };
    let floating = html! {
        div class="queue" role="status" data-js="queue" hidden {
            (icon("download"))
            span class="queue__text" data-js="queue-text" {}
            svg class="bar queue__bar" viewBox="0 0 100 6" preserveAspectRatio="none" aria-hidden="true" {
                rect class="bar__track" width="100" height="6" {}
                rect class="bar__fill" width="0" height="6" data-js="queue-fill" {}
            }
            button class="btn btn--icon queue__stop" type="button" data-js="queue-stop"
                aria-label=(ctx.t("browser.queue_stop")) { (icon("x")) }
        }
    };
    app(ctx, &v.title, &v.crumbs, main, floating)
}

/// Rename, the move/copy folder picker and the name-clash question for `assets/ops.js`
/// (provisional markup until the design delivers these dialogs).
fn ops_dialogs(ctx: &Ctx) -> Markup {
    html! {
        dialog class="dialog" data-js="rename-dialog" aria-labelledby="rename-title" {
            form class="dialog__form" method="dialog" {
                h2 class="dialog__title" id="rename-title" { (ctx.t("browser.rename_title")) }
                div class="field" data-js="rename-field" {
                    label class="field__label" for="rename-name" { (ctx.t("browser.rename_label")) }
                    div class="field__control" {
                        input class="field__input" id="rename-name" type="text" required maxlength="255"
                            autocomplete="off" spellcheck="false" aria-describedby="rename-error";
                    }
                    p class="field__error" id="rename-error" data-js="rename-error" role="alert" {}
                }
                div class="dialog__actions" {
                    button class="btn" type="button" data-js="dialog-cancel" { (ctx.t("common.cancel")) }
                    button class="btn btn--primary" type="submit" value="go" { (ctx.t("browser.rename_submit")) }
                }
            }
        }
        dialog class="dialog picker" data-js="picker" aria-labelledby="picker-title" {
            form class="dialog__form" method="dialog" {
                h2 class="dialog__title" id="picker-title" data-js="picker-title" {}
                nav class="picker__path" aria-label=(ctx.t("browser.location")) data-js="picker-path" {}
                ul class="picker__list" data-js="picker-list" {}
                p class="dialog__text" data-js="picker-note" {}
                div class="dialog__actions" {
                    button class="btn" type="button" data-js="dialog-cancel" { (ctx.t("common.cancel")) }
                    button class="btn btn--primary" type="submit" value="go" data-js="picker-go" {}
                }
            }
        }
        dialog class="name-clash" data-js="op-clash" aria-labelledby="op-clash-title" {
            form class="name-clash__form" method="dialog" {
                h2 class="name-clash__title" id="op-clash-title" data-js="clash-title" {}
                p class="name-clash__existing" data-js="clash-existing" {}
                div class="name-clash__actions" {
                    button type="submit" value="keep_both" autofocus { (ctx.t("upload.keep_both")) }
                    button type="submit" value="replace" data-js="clash-replace" { (ctx.t("upload.replace")) }
                    button type="submit" value="skip" { (ctx.t("upload.skip")) }
                }
                label class="name-clash__all" data-js="clash-all-label" {
                    input type="checkbox" data-js="clash-all";
                    " " span data-js="clash-all-text" data-t=(ctx.t("upload.apply_all")) {}
                }
            }
        }
    }
}

/// One line of the shortcut overview: the keys and the i18n key of what they do.
type KeyRow = (String, &'static str);

/// The shortcut overview (`?`) for the visitor's key map.
pub fn keys_help(ctx: &Ctx) -> Markup {
    let ctrl = ctx.t("keys.ctrl");
    let k = |s: &str| s.replace("Ctrl", ctrl);
    // Accounts' filter field searches every library on Enter.
    let filter_key = if ctx.csrf.is_some() {
        "keys.filter_search"
    } else {
        "keys.filter"
    };
    let (list, viewer): (Vec<KeyRow>, Vec<KeyRow>) = if ctx.keys == "vim" {
        (
            vec![
                ("j / k".into(), "keys.move_cursor"),
                ("gg / G".into(), "keys.top_bottom"),
                (format!("l / {}", ctx.t("keys.enter")), "keys.open"),
                (format!("h / {}", ctx.t("keys.backspace")), "keys.up"),
                ("/".into(), filter_key),
                ("n / N".into(), "keys.next_match"),
                ("Esc".into(), "keys.clear"),
                (ctx.t("keys.space").into(), "keys.toggle"),
                ("V".into(), "keys.range"),
                ("yy".into(), "keys.copy"),
                ("dd".into(), "keys.cut"),
                ("p".into(), "keys.paste"),
                ("D".into(), "keys.delete"),
                ("r".into(), "keys.rename"),
                ("o".into(), "keys.new_folder"),
                ("s".into(), "keys.share"),
                ("u".into(), "keys.upload"),
                ("z".into(), "keys.zip"),
                ("?".into(), "keys.help"),
            ],
            vec![
                ("h / l".into(), "keys.prev_next"),
                ("i".into(), "keys.info"),
                ("Esc".into(), "keys.zoom_out"),
                ("q".into(), "keys.close"),
            ],
        )
    } else {
        (
            vec![
                ("↑ / ↓".into(), "keys.move_cursor"),
                (
                    format!("{} / {}", ctx.t("keys.home"), ctx.t("keys.end")),
                    "keys.top_bottom",
                ),
                (ctx.t("keys.enter").into(), "keys.open"),
                ("Alt+↑".into(), "keys.up"),
                ("/".into(), filter_key),
                ("Esc".into(), "keys.clear"),
                (ctx.t("keys.space").into(), "keys.toggle"),
                (format!("{}+↑ / ↓", ctx.t("keys.shift")), "keys.range"),
                (k("Ctrl+A"), "keys.select_all"),
                (k("Ctrl+C"), "keys.copy"),
                (k("Ctrl+X"), "keys.cut"),
                (k("Ctrl+V"), "keys.paste"),
                (ctx.t("keys.del").into(), "keys.delete"),
                ("F2".into(), "keys.rename"),
                ("?".into(), "keys.help"),
            ],
            vec![
                ("← / →".into(), "keys.prev_next"),
                ("i".into(), "keys.info"),
                ("Esc".into(), "keys.zoom_out_close"),
            ],
        )
    };
    html! {
        dialog class="dialog keys" data-js="keys-help" aria-labelledby="keys-title" {
            form class="dialog__form" method="dialog" {
                h2 class="dialog__title" id="keys-title" { (ctx.t("keys.title")) }
                p class="dialog__text" {
                    (if ctx.keys == "vim" { ctx.t("keys.intro_vim") } else { ctx.t("keys.intro_standard") })
                }
                table class="keys__table" {
                    tbody {
                        @for (key, what) in &list {
                            tr { th scope="row" { kbd { (key) } } td { (ctx.t(what)) } }
                        }
                    }
                }
                h3 class="keys__group" { (ctx.t("keys.viewer")) }
                table class="keys__table" {
                    tbody {
                        @for (key, what) in &viewer {
                            tr { th scope="row" { kbd { (key) } } td { (ctx.t(what)) } }
                        }
                    }
                }
                div class="dialog__actions" {
                    button class="btn btn--primary" type="submit" value="close" { (ctx.t("keys.close")) }
                }
            }
        }
    }
}

fn file_row(ctx: &Ctx, r: &Row) -> Markup {
    html! {
        tr class="files__row" data-type=(r.ftype) data-js="row" data-name=(r.name)
            data-dir=[r.is_dir.then_some("1")] data-size=(r.bytes)
            data-share=[r.share_href.as_deref()] data-dl=[r.download_href.as_deref()] id=(r.id) {
            td class="files__check" {
                input type="checkbox" name="n" value=(r.name) form="sel" data-js="pick"
                    aria-label=(ctx.tf("browser.select_item", &[("name", &r.name)]));
            }
            td class="files__icon" data-js=[r.thumb.is_some().then_some("thumb-box")] {
                @if let Some(src) = &r.thumb {
                    img class="thumb" src=(src) alt="" width="40" height="40" loading="lazy" decoding="async" data-js="thumb";
                    template data-js="thumb-fallback" { (file_icon(r.ftype)) }
                } @else {
                    (file_icon(r.ftype))
                }
            }
            td class="files__name" {
                a class="files__link" href=(r.href) data-js="row-link" { (r.name) }
                @if let Some(title) = &r.shared {
                    " "
                    span class="sharebadge" title=(title) data-js="sharebadge" {
                        (icon("share"))
                        span class="sharebadge__label" { (ctx.t("browser.shared")) }
                    }
                }
                span class="files__meta" { (r.meta) }
            }
            td class="files__size" data-js=[r.is_dir.then_some("du")] { (r.size) }
            td class="files__date" { time datetime=(r.modified_iso) { (r.modified) } }
            td class="files__menu" {
                button class="btn btn--icon" type="button" data-js="row-menu-open" aria-haspopup="menu"
                    aria-label=(ctx.tf("browser.actions_for", &[("name", &r.name)])) { (icon("more")) }
            }
        }
    }
}

/// A failed operation: what went wrong (optionally per item) and the way back.
pub fn problems(
    ctx: &Ctx,
    title: &str,
    intro: &str,
    items: &[String],
    back: Option<&str>,
) -> Markup {
    layout(
        ctx,
        title,
        html! {
            h1 class="error__title" { (title) }
            p class="error__body" role="alert" { (intro) }
            @if !items.is_empty() {
                ul class="error__items" {
                    @for i in items { li { (i) } }
                }
            }
            @if let Some(href) = back {
                p { a class="error__back" href=(href) { (ctx.t("ops.back")) } }
            }
        },
    )
}

pub struct TrashRow {
    pub id: String,
    pub name: String,
    pub is_dir: bool,
    pub location: String,
    pub location_href: String,
    pub deleted: String,
    pub by: String,
    pub size: String,
    pub until: String,
    pub note: Option<String>,
}

pub struct TrashGroup {
    pub volume: String,
    pub summary: String,
    pub rows: Vec<TrashRow>,
}

pub struct TrashView {
    pub admin: bool,
    pub csrf: String,
    pub groups: Vec<TrashGroup>,
}

pub fn trash(ctx: &Ctx, v: &TrashView) -> Markup {
    let title = ctx.t("trash.title");
    layout(
        ctx,
        title,
        html! {
            h1 class="trash__title" { (title) }
            p class="trash__intro" {
                (if v.admin { ctx.t("trash.intro_admin") } else { ctx.t("trash.intro_user") })
            }
            @if v.groups.is_empty() {
                p class="trash__empty" { (ctx.t("trash.empty")) }
            }
            @for (i, g) in v.groups.iter().enumerate() {
                section class="trash-volume" aria-labelledby=(format!("trash-volume-{i}")) {
                    h2 class="trash-volume__title" id=(format!("trash-volume-{i}")) { (g.volume) }
                    p class="trash-volume__summary" { (g.summary) }
                    @if v.admin {
                        form class="trash-volume__empty" method="post" action="/.cc/trash/empty" {
                            input type="hidden" name="csrf" value=(v.csrf);
                            input type="hidden" name="vol" value=(g.volume);
                            label class="trash-volume__confirm" {
                                input type="checkbox" name="confirm" value="1" required;
                                " " (ctx.t("trash.empty_confirm"))
                            }
                            button type="submit" { (ctx.t("trash.empty_now")) }
                        }
                    }
                    table class="trash-volume__table" {
                        thead {
                            tr {
                                th scope="col" { (ctx.t("trash.col_name")) }
                                th scope="col" { (ctx.t("trash.col_location")) }
                                th scope="col" { (ctx.t("trash.col_deleted")) }
                                @if v.admin { th scope="col" { (ctx.t("trash.col_by")) } }
                                th scope="col" { (ctx.t("trash.col_size")) }
                                th scope="col" { (ctx.t("trash.col_until")) }
                                th scope="col" { span class="vh" { (ctx.t("trash.col_actions")) } }
                            }
                        }
                        tbody {
                            @for r in &g.rows {
                                tr class="trash-item" data-kind=(if r.is_dir { "dir" } else { "file" }) {
                                    th scope="row" class="trash-item__name" {
                                        (r.name)
                                        @if let Some(n) = &r.note {
                                            " " span class="trash-item__note" { (n) }
                                        }
                                    }
                                    td class="trash-item__location" { a href=(r.location_href) { (r.location) } }
                                    td class="trash-item__deleted" { (r.deleted) }
                                    @if v.admin { td class="trash-item__by" { (r.by) } }
                                    td class="trash-item__size" { (r.size) }
                                    td class="trash-item__until" { (r.until) }
                                    td class="trash-item__actions" {
                                        form method="post" action="/.cc/trash/restore" {
                                            input type="hidden" name="csrf" value=(v.csrf);
                                            input type="hidden" name="id" value=(r.id);
                                            button type="submit"
                                                aria-label=(ctx.tf("trash.restore_item", &[("name", &r.name)])) {
                                                (ctx.t("trash.restore"))
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        },
    )
}

// ---- admin tables and their forms (review Q26) -------------------------------------------

/// One value of a "shown once" box.
pub struct SecretField<'a> {
    /// The field's id (`secret-…`): its label and copy button point at it.
    pub id: &'a str,
    pub label: &'a str,
    pub value: &'a str,
    /// The copy button's label.
    pub copy: &'a str,
}

/// The one "shown once" box (review Q26) for every secret the app shows a single time:
/// one-time passwords, agent and API tokens, app passwords, share and public-upload
/// passwords. The warning, then each value in a read-only field with its label (what it is
/// for) and a copy button (`copy.js` shows the buttons; without script the fields stay
/// selectable). Pages with a box are sent `no-store`.
pub fn secret_box(warning: &str, fields: &[SecretField]) -> Markup {
    html! {
        div class="secret-box" {
            p class="banner secret-box__warning" data-state="warning" role="status" { (warning) }
            @for f in fields {
                div class="field secret-box__field" {
                    label class="field__label" for=(f.id) { (f.label) }
                    div class="field__control" {
                        input class="field__input secret-box__value" id=(f.id) type="text" readonly value=(f.value)
                            spellcheck="false" autocomplete="off";
                        button class="btn btn--quiet secret-box__copy" type="button" data-js="copy" data-copy=(f.id) hidden {
                            (icon("copy"))
                            span class="btn__label" { (f.copy) }
                        }
                    }
                }
            }
        }
    }
}

/// The answer to a create that made a secret: its title, the box (and whatever `body`
/// adds), the way back. `forms.js` shows this block in the dialog the form was posted
/// from; without script it is the page.
pub fn secret_result(title: &str, body: Markup, back: (&str, &str)) -> Markup {
    html! {
        section class="secret-result" data-js="secret-result" aria-labelledby="secret-title" {
            h1 class="secret-result__title" id="secret-title" { (title) }
            (body)
            p class="secret-result__back" data-js="secret-back" { a href=(back.0) { (back.1) } }
        }
    }
}

/// A create form behind its button (review Q26).
pub struct Adder<'a> {
    /// Unique on the page (`add-…`).
    pub id: &'a str,
    /// The button: a short noun after "+" ("Account"), or (`plus` false) an action of its
    /// own ("Open uploads").
    pub button: &'a str,
    pub plus: bool,
    /// What the button does, for screen readers ("Create account").
    pub label: &'a str,
    pub title: &'a str,
    pub action: &'a str,
    pub submit: &'a str,
    /// The last post of this form failed: open, with the message.
    pub error: Option<&'a str>,
}

/// A create form behind a "+ …" button. Without script a `<details>`: the button opens the
/// form in place and it posts to its page as always. With script (`forms.js`) the form
/// opens in a dialog, posts in the background and shows the answer there (a "shown once"
/// box, or the error next to the fields); "Done" loads the page again.
pub fn adder(ctx: &Ctx, a: &Adder, fields: Markup) -> Markup {
    let title_id = format!("{}-title", a.id);
    html! {
        details class="adder" id=(a.id) data-js="adder" open[a.error.is_some()]
            data-t-done=(ctx.t("share_dialog.done")) data-t-failed=(ctx.t("ops.failed")) {
            @if a.plus {
                summary class="btn adder__button" aria-label=(a.label) title=(a.label) {
                    span class="adder__plus" aria-hidden="true" { "+" }
                    span class="btn__label" aria-hidden="true" { (a.button) }
                }
            } @else {
                summary class="btn adder__button" { span class="btn__label" { (a.button) } }
            }
            form class="dialog__form adder__form" method="post" action=(a.action) aria-labelledby=(title_id) {
                h3 class="dialog__title adder__title" id=(title_id) { (a.title) }
                p class="banner" data-state="error" role="alert" data-js="form-error" hidden[a.error.is_none()] {
                    (a.error.unwrap_or(""))
                }
                (fields)
                div class="dialog__actions" {
                    button class="btn" type="button" data-js="dialog-cancel" hidden { (ctx.t("common.cancel")) }
                    button class="btn btn--primary" type="submit" { (a.submit) }
                }
            }
        }
    }
}

/// A labelled field of an admin form (the design's `.field`).
pub fn form_field(id: &str, label: &str, control: Markup, hint: Option<&str>) -> Markup {
    html! {
        div class="field" {
            label class="field__label" for=(id) { (label) }
            (control)
            @if let Some(h) = hint {
                p class="field__hint" { (h) }
            }
        }
    }
}

/// An action in a table row: one button that posts `hidden` to `action`. `confirm`
/// (destructive actions) is asked first in the page's confirm dialog with script; without
/// script the post goes at once, as it always did.
pub fn row_action(action: &str, hidden: Markup, label: &str, confirm: Option<&str>) -> Markup {
    let class = if confirm.is_some() {
        "btn btn--quiet btn--danger row-action__button"
    } else {
        "btn btn--quiet row-action__button"
    };
    html! {
        form class="row-action" method="post" action=(action) data-confirm=[confirm] {
            (hidden)
            button class=(class) type="submit" { (label) }
        }
    }
}

/// The confirm dialog for row actions with `data-confirm` (`forms.js`): the question, then
/// Cancel and the action's own label.
pub fn confirm_dialog(ctx: &Ctx) -> Markup {
    html! {
        dialog class="dialog" data-js="confirm-dialog" aria-labelledby="confirm-title" {
            form class="dialog__form" method="dialog" {
                h2 class="dialog__title" id="confirm-title" data-js="confirm-text" {}
                div class="dialog__actions" {
                    button class="btn" type="button" data-js="dialog-cancel" { (ctx.t("common.cancel")) }
                    button class="btn btn--primary" type="submit" value="ok" data-js="confirm-ok" {}
                }
            }
        }
    }
}

/// Small tags in an admin table (volume flags, account states). `title`: the long text.
pub fn tag(text: &str, title: Option<&str>, state: Option<&str>) -> Markup {
    html! {
        span class="tag" title=[title] data-state=[state] { (text) }
    }
}

pub fn error_page(ctx: &Ctx, title: &str, body: &str) -> Markup {
    layout(
        ctx,
        title,
        html! {
            h1 class="error__title" { (title) }
            p class="error__body" { (body) }
            p { a class="error__home" href="/" { (ctx.t("error.back_home")) } }
        },
    )
}

pub struct LoginView {
    pub next: String,
    pub username: String,
    pub error: Option<String>,
}

pub fn login(ctx: &Ctx, v: &LoginView) -> Markup {
    // The sign-in page keeps the brand and gets the language switch.
    let ctx = &Ctx {
        lang_switch: Some(format!("/.cc/login?next={}", super::files::enc(&v.next))),
        ..ctx.clone()
    };
    gate(
        ctx,
        ctx.t("login.title"),
        "user",
        html! {
            form class="gate__form" method="post" action="/.cc/login" {
                input type="hidden" name="next" value=(v.next);
                (gate_field(ctx, GateField {
                    id: "login-user", name: "username", label: ctx.t("login.username"), kind: "text",
                    value: &v.username, autocomplete: "username", minlength: None, hint: None, error: None,
                }))
                (gate_field(ctx, GateField {
                    id: "login-pw", name: "password", label: ctx.t("login.password"), kind: "password",
                    value: "", autocomplete: "current-password", minlength: None, hint: None,
                    error: v.error.as_deref(),
                }))
                button class="btn btn--primary btn--block gate__submit" type="submit" {
                    span class="btn__label" { (ctx.t("login.submit")) }
                }
            }
        },
    )
}

/// One field of a gate form (`proto/share-password.html`); password fields get the
/// reveal button.
pub struct GateField<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub label: &'a str,
    /// `text` or `password`.
    pub kind: &'a str,
    pub value: &'a str,
    pub autocomplete: &'a str,
    pub minlength: Option<&'a str>,
    pub hint: Option<&'a str>,
    pub error: Option<&'a str>,
}

pub fn gate_field(ctx: &Ctx, f: GateField) -> Markup {
    let error_id = format!("{}-error", f.id);
    let hint_id = format!("{}-hint", f.id);
    let described: Vec<&str> = [
        f.hint.map(|_| hint_id.as_str()),
        f.error.map(|_| error_id.as_str()),
    ]
    .into_iter()
    .flatten()
    .collect();
    html! {
        div class="field" data-state=[f.error.map(|_| "error")] {
            label class="field__label" for=(f.id) { (f.label) }
            div class="field__control" {
                input class="field__input" id=(f.id) name=(f.name) type=(f.kind) value=(f.value)
                    autocomplete=(f.autocomplete) autocapitalize="off" spellcheck="false" required
                    minlength=[f.minlength]
                    aria-invalid=[f.error.map(|_| "true")]
                    aria-describedby=[(!described.is_empty()).then(|| described.join(" "))];
                @if f.kind == "password" {
                    button class="field__reveal btn btn--icon" type="button" aria-label=(ctx.t("common.show_password"))
                        aria-pressed="false" data-js="pw-reveal" hidden { (icon("eye")) }
                }
            }
            @if let Some(h) = f.hint {
                p class="field__hint" id=(hint_id) { (h) }
            }
            @if let Some(e) = f.error {
                p class="field__error" id=(error_id) role="alert" { (e) }
            }
        }
    }
}

pub struct PasswordView {
    /// First sign-in of an account with a one-time password: no current password asked.
    pub forced: bool,
    pub csrf: String,
    pub error: Option<String>,
    /// The error belongs to the current password (wrong, or too many tries).
    pub error_on_current: bool,
    pub saved: bool,
}

pub fn password(ctx: &Ctx, v: &PasswordView) -> Markup {
    let min = crate::auth::password::MIN_ACCOUNT_PASSWORD.to_string();
    let hint = ctx.tf("password.hint", &[("min", &min)]);
    gate(
        ctx,
        ctx.t("password.title"),
        "lock",
        html! {
            @if v.forced {
                p class="gate__text" { (ctx.t("password.forced_intro")) }
            }
            @if v.saved {
                p class="gate__text" role="status" { (ctx.t("password.saved")) }
                p { a class="btn btn--primary btn--block gate__submit" href="/" { (ctx.t("error.back_home")) } }
            } @else {
                form class="gate__form" method="post" action="/.cc/password" {
                    input type="hidden" name="csrf" value=(v.csrf);
                    @if !v.forced {
                        (gate_field(ctx, GateField {
                            id: "pw-current", name: "current", label: ctx.t("password.current"), kind: "password",
                            value: "", autocomplete: "current-password", minlength: None, hint: None,
                            error: v.error.as_deref().filter(|_| v.error_on_current),
                        }))
                    }
                    (gate_field(ctx, GateField {
                        id: "pw-new", name: "new", label: ctx.t("password.new"), kind: "password",
                        value: "", autocomplete: "new-password", minlength: Some(&min), hint: Some(&hint),
                        error: v.error.as_deref().filter(|_| !v.error_on_current),
                    }))
                    (gate_field(ctx, GateField {
                        id: "pw-repeat", name: "repeat", label: ctx.t("password.repeat"), kind: "password",
                        value: "", autocomplete: "new-password", minlength: Some(&min), hint: None,
                        error: None,
                    }))
                    button class="btn btn--primary btn--block gate__submit" type="submit" {
                        span class="btn__label" { (ctx.t("password.submit")) }
                    }
                }
            }
        },
    )
}

/// What the viewer's stage shows.
pub enum ViewerBody {
    /// A picture: the large thumbnail, and the original for 100 %.
    Image {
        src: String,
        /// The file itself.
        full: String,
        /// Browsers show the original themselves: zooming in loads it.
        zoom_full: bool,
        /// Width and height in pixels, where the file's header says them.
        dims: Option<(u32, u32)>,
    },
    /// The large thumbnail of a 3D model, G-code or SVG.
    Rendered {
        src: String,
    },
    Video {
        src: String,
        poster: String,
    },
    Audio {
        src: String,
    },
    Pdf {
        src: String,
    },
    Text {
        text: String,
        truncated: bool,
    },
    /// Already sanitized HTML.
    Markdown {
        html: String,
        truncated: bool,
    },
    None,
}

impl ViewerBody {
    pub fn state(&self) -> &'static str {
        match self {
            ViewerBody::Image { .. } => "image",
            ViewerBody::Rendered { .. } => "rendered",
            ViewerBody::Video { .. } => "video",
            ViewerBody::Audio { .. } => "audio",
            ViewerBody::Pdf { .. } => "pdf",
            ViewerBody::Text { .. } => "text",
            ViewerBody::Markdown { .. } => "markdown",
            ViewerBody::None => "none",
        }
    }

    /// The stage is a thumbnail that can fail to load (then the page script shows the
    /// "no preview" stage instead).
    pub fn thumb(&self) -> bool {
        matches!(self, ViewerBody::Image { .. } | ViewerBody::Rendered { .. })
    }
}

/// The viewer's "move to the trash".
pub struct ViewerDelete {
    /// The folder the form posts to.
    pub action: String,
    pub csrf: String,
    /// "Deleted items stay in the trash for 30 days."
    pub note: String,
}

pub struct ViewerView {
    pub name: String,
    pub ftype: &'static str,
    pub type_label: String,
    pub size: String,
    pub modified: String,
    /// "Volume / folder / folder".
    pub location: String,
    /// "4,032 × 3,024 px", for pictures whose header says it.
    pub dimensions: Option<String>,
    pub body: ViewerBody,
    pub download_href: String,
    /// The folder, on the page and at the row that list this file.
    pub close_href: String,
    /// "3 / 18": the place among the folder's files, in the listing's order.
    pub position: Option<(usize, usize)>,
    pub prev_href: Option<String>,
    pub next_href: Option<String>,
    /// The next file's picture, fetched ahead by the page script.
    pub next_preload: Option<String>,
    pub delete: Option<ViewerDelete>,
    pub share_href: Option<String>,
    pub info_open: bool,
    /// This page with the info panel the other way round.
    pub info_href: String,
}

/// The picture, player or text of a single shared file (the share's file card; the viewer
/// page has its own stage, [`viewer`]).
pub fn viewer_stage(
    ctx: &Ctx,
    name: &str,
    ftype: &str,
    body: &ViewerBody,
    download: &str,
) -> Markup {
    html! {
        div class="viewer__stage" data-state=(body.state()) data-js=[body.thumb().then_some("thumb-box")] {
            @match body {
                ViewerBody::Image { src, full, .. } => {
                    a class="viewer__picture" href=(full) {
                        img class="viewer__image" src=(src) alt=(name) data-js="thumb";
                    }
                    a class="viewer__full-size" href=(full) { (ctx.t("viewer.full_size")) }
                }
                ViewerBody::Rendered { src } => {
                    img class="viewer__image" src=(src) alt=(name) data-js="thumb";
                }
                ViewerBody::Video { src, poster } => {
                    video class="viewer__video" src=(src) poster=(poster) controls preload="metadata" {}
                    p class="viewer__hint" { (ctx.t("viewer.no_playback")) }
                }
                ViewerBody::Audio { src } => {
                    audio class="viewer__audio" src=(src) controls preload="metadata" {}
                    p class="viewer__hint" { (ctx.t("viewer.no_playback")) }
                }
                ViewerBody::Pdf { src } => {
                    iframe class="viewer__pdf" src=(src) title=(name) {}
                }
                ViewerBody::Text { text, truncated } => {
                    pre class="viewer__text" { (text) }
                    @if *truncated {
                        p class="viewer__hint" { (ctx.t("viewer.truncated")) }
                    }
                }
                ViewerBody::Markdown { html, truncated } => {
                    div class="viewer__markdown" { (maud::PreEscaped(html)) }
                    @if *truncated {
                        p class="viewer__hint" { (ctx.t("viewer.truncated")) }
                    }
                }
                ViewerBody::None => {
                    (no_preview(ctx, ftype, download))
                }
            }
            @if body.thumb() {
                // Swapped in by app.js when the thumbnail fails to load.
                template data-js="thumb-fallback" data-state="none" {
                    (no_preview(ctx, ftype, download))
                }
            }
        }
    }
}

/// Type icon, "no preview" and a download link: the card of a file without a preview.
fn no_preview(ctx: &Ctx, ftype: &str, download: &str) -> Markup {
    html! {
        (file_icon(ftype))
        p class="viewer__none" { (ctx.t("viewer.no_preview")) }
        a class="viewer__download-big" href=(download) download { (ctx.t("viewer.download")) }
    }
}

/// The viewer's stage of a file without a preview: type icon, name, a download button.
fn viewer_none(ctx: &Ctx, v: &ViewerView) -> Markup {
    html! {
        div class="viewer__nothing" {
            (file_icon(v.ftype))
            p class="viewer__nothing-name" { (v.name) }
            p class="viewer__hint" { (ctx.t("viewer.no_preview")) }
            a class="btn btn--primary viewer__nothing-download" href=(v.download_href) download {
                (icon("download"))
                span class="btn__label" { (ctx.t("viewer.download")) }
            }
        }
    }
}

/// An action in the viewer's top bar: an icon with its name (the label shows on wide
/// screens only, so the name is on the control itself).
fn viewer_action_inner(icon_id: &str, label: &str) -> Markup {
    html! {
        (icon(icon_id))
        span class="btn__label viewer__label" aria-hidden="true" { (label) }
    }
}

/// The viewer (`?view`): a page without the app shell. A top bar (close, name, "3 / 18",
/// download, share, delete, info) over a stage that is dark in both themes and solid
/// whatever the glass setting says (review Q7, Q18, Q31); the content fits the stage.
/// Previous/next, close, download, delete and the info panel are links and forms;
/// `assets/viewer.js` adds zoom, swipe, the delete question and toggles the info panel in
/// place. Styled by `assets/viewer.css` (provisional until the design delivers the screen).
pub fn viewer(ctx: &Ctx, v: &ViewerView) -> Markup {
    let ctx = &Ctx {
        // Only its own scripts (app.js comes with every page): nothing here uploads.
        scripts: if v.share_href.is_some() {
            vec!["viewer.js", "copy.js", "share.js", "keys.js"]
        } else {
            vec!["viewer.js", "keys.js"]
        },
        styles: {
            let mut s = ctx.styles.clone();
            s.push(assets::url("viewer.css"));
            s
        },
        // The stage is dark for everyone: the skin's dark palette, frosted (solid here),
        // its own opacity.
        theme: Some("dark"),
        glass: "frosted",
        opacity: None,
        ..ctx.clone()
    };
    let body = &v.body;
    let position = v.position.map(|(n, total)| {
        (
            format!("{} / {}", ctx.number(n as u64), ctx.number(total as u64)),
            ctx.tf(
                "viewer.position",
                &[
                    ("n", &ctx.number(n as u64)),
                    ("total", &ctx.number(total as u64)),
                ],
            ),
        )
    });
    let main = html! {
        main class="viewer" id="main" data-type=(v.ftype) data-js="viewer" {
            header class="viewer__bar" {
                a class="btn btn--icon viewer__btn viewer__close" href=(v.close_href) data-js="viewer-close"
                    aria-label=(ctx.t("viewer.close")) title=(ctx.t("viewer.close")) { (icon("x")) }
                div class="viewer__title" {
                    h1 class="viewer__name" id="viewer-name" title=(v.name) { (v.name) }
                    @if let Some((short, long)) = &position {
                        p class="viewer__count" {
                            span aria-hidden="true" { (short) }
                            span class="vh" { (long) }
                        }
                    }
                }
                div class="viewer__actions" role="group" aria-label=(ctx.t("viewer.actions")) {
                    a class="btn btn--quiet viewer__btn" href=(v.download_href) download
                        aria-label=(ctx.t("viewer.download")) title=(ctx.t("viewer.download")) {
                        (viewer_action_inner("download", ctx.t("viewer.download")))
                    }
                    @if let Some(href) = &v.share_href {
                        a class="btn btn--quiet viewer__btn viewer__share" href=(href) data-js="share-open"
                            aria-label=(ctx.t("viewer.share")) title=(ctx.t("viewer.share")) {
                            (viewer_action_inner("share", ctx.t("viewer.share")))
                        }
                    }
                    @if let Some(d) = &v.delete {
                        form class="viewer__delete" method="post" action=(d.action) data-js="viewer-delete" {
                            input type="hidden" name="csrf" value=(d.csrf);
                            input type="hidden" name="op" value="delete";
                            input type="hidden" name="n" value=(v.name);
                            button class="btn btn--quiet btn--danger viewer__btn" type="submit"
                                aria-label=(ctx.t("viewer.delete")) title=(ctx.t("viewer.delete")) {
                                (viewer_action_inner("trash", ctx.t("viewer.delete")))
                            }
                        }
                    }
                    a class="btn btn--quiet viewer__btn viewer__info-toggle" href=(v.info_href) data-js="viewer-info"
                        aria-controls="viewer-info" aria-expanded=(v.info_open)
                        aria-label=(ctx.t("viewer.info")) title=(ctx.t("viewer.info")) {
                        (viewer_action_inner("info", ctx.t("viewer.info")))
                    }
                }
            }
            div class="viewer__body" {
                div class="viewer__main" {
                    div class="viewer__stage" data-state=(body.state())
                        data-js=(if body.thumb() { "viewer-stage thumb-box" } else { "viewer-stage" }) {
                        @match body {
                            ViewerBody::Image { src, full, zoom_full, dims } => {
                                // Without scripts the picture links to the original; with
                                // them a click switches between fit and 100 %.
                                a class="viewer__picture" href=(full) aria-label=(ctx.t("viewer.full_size"))
                                    draggable="false" data-js="viewer-zoom" {
                                    img class="viewer__image" src=(src) alt=(v.name) draggable="false"
                                        data-js="thumb viewer-image" data-full=[zoom_full.then_some(full)]
                                        data-w=[dims.map(|d| d.0)] data-h=[dims.map(|d| d.1)];
                                }
                            }
                            ViewerBody::Rendered { src } => {
                                img class="viewer__image" src=(src) alt=(v.name) draggable="false"
                                    data-js="thumb viewer-image";
                            }
                            ViewerBody::Video { src, poster } => {
                                video class="viewer__video" src=(src) poster=(poster) controls preload="metadata" {}
                                p class="viewer__hint" { (ctx.t("viewer.no_playback")) }
                            }
                            ViewerBody::Audio { src } => {
                                div class="viewer__nothing" {
                                    (file_icon(v.ftype))
                                    p class="viewer__nothing-name" { (v.name) }
                                    audio class="viewer__audio" src=(src) controls preload="metadata" {}
                                    p class="viewer__hint" { (ctx.t("viewer.no_playback")) }
                                }
                            }
                            ViewerBody::Pdf { src } => {
                                iframe class="viewer__pdf" src=(src) title=(v.name) {}
                            }
                            ViewerBody::Text { text, truncated } => {
                                div class="viewer__sheet" tabindex="0" {
                                    pre class="viewer__text" { (text) }
                                    @if *truncated {
                                        p class="viewer__hint" { (ctx.t("viewer.truncated")) }
                                    }
                                }
                            }
                            ViewerBody::Markdown { html, truncated } => {
                                div class="viewer__sheet" tabindex="0" {
                                    div class="viewer__markdown" { (maud::PreEscaped(html)) }
                                    @if *truncated {
                                        p class="viewer__hint" { (ctx.t("viewer.truncated")) }
                                    }
                                }
                            }
                            ViewerBody::None => {
                                (viewer_none(ctx, v))
                            }
                        }
                        @if body.thumb() {
                            // Swapped in by app.js when the thumbnail fails to load.
                            template data-js="thumb-fallback" data-state="none" {
                                (viewer_none(ctx, v))
                            }
                        }
                    }
                    nav class="viewer__nav" aria-label=(ctx.t("viewer.nav")) {
                        @if let Some(h) = &v.prev_href {
                            a class="viewer__arrow" data-dir="prev" rel="prev" href=(h) data-js="viewer-prev"
                                aria-label=(ctx.t("viewer.prev")) title=(ctx.t("viewer.prev")) { (icon("chevron-left")) }
                        }
                        @if let Some(h) = &v.next_href {
                            a class="viewer__arrow" data-dir="next" rel="next" href=(h) data-js="viewer-next"
                                data-preload=[v.next_preload.as_deref()]
                                aria-label=(ctx.t("viewer.next")) title=(ctx.t("viewer.next")) { (icon("chevron-right")) }
                        }
                    }
                }
                aside class="viewer__info" id="viewer-info" aria-label=(ctx.t("viewer.info"))
                    data-js="viewer-info-panel" hidden[!v.info_open] {
                    h2 class="viewer__info-title" { (ctx.t("viewer.info")) }
                    dl class="viewer__facts" {
                        dt { (ctx.t("viewer.size")) } dd { (v.size) }
                        @if let Some(d) = &v.dimensions {
                            dt { (ctx.t("viewer.dimensions")) } dd { (d) }
                        }
                        dt { (ctx.t("viewer.modified")) } dd { (v.modified) }
                        dt { (ctx.t("viewer.type")) } dd { (v.type_label) }
                        dt { (ctx.t("viewer.location")) } dd { (v.location) }
                    }
                }
            }
            @if let Some(d) = &v.delete {
                dialog class="dialog" data-js="viewer-delete-dialog" aria-labelledby="viewer-delete-title" {
                    form class="dialog__form" method="dialog" {
                        h2 class="dialog__title" id="viewer-delete-title" {
                            (ctx.tf("browser.delete_title_name", &[("name", &v.name)]))
                        }
                        p class="dialog__text" { (d.note) }
                        div class="dialog__actions" {
                            button class="btn" type="submit" value="cancel" { (ctx.t("common.cancel")) }
                            button class="btn btn--danger" type="submit" value="delete" autofocus { (ctx.t("browser.delete")) }
                        }
                    }
                }
            }
            @if let (Some(_), Some(csrf)) = (&v.share_href, ctx.csrf) {
                (super::share_views::share_dialog(ctx, csrf))
            }
            @if ctx.keys != "off" {
                (keys_help(ctx))
            }
        }
    };
    skeleton(ctx, &v.name, "page page--viewer", false, main)
}
