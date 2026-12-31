use std::collections::BTreeMap;
use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, DropdownButton};
use gpui_kit::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::component::{ActiveTheme, Icon, Sizable};
use gpui_kit::{
    div, img, linear_color_stop, linear_gradient, px, AnyElement, Context, Entity, FontWeight,
    InteractiveElement, IntoElement, ObjectFit, ParentElement, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, StyledImage, Task, WeakEntity, Window,
};

use crate::models::{MediaDetail, MediaType};
use crate::nav::Navigation;
use crate::player::Player;
use crate::repository::{credits as credits_repo, media};
use crate::state::AppState;
use crate::theme::{self, M3Type};
use crate::views::widgets::{format_duration_long, format_size, vertical_scrollbar};

pub struct DetailPage {
    state: AppState,
    nav: Entity<Navigation>,
    scroll: ScrollHandle,
    /// 选集横向滚动条的位置。切季时回到最左。
    episode_scroll: ScrollHandle,
    media_id: i64,
    detail: Option<MediaDetail>,
    episodes: Vec<media::EpisodeRow>,
    /// 剧集/动画的各季行（每季独立的海报、背景图、简介、评分、演职员）。
    seasons: Vec<media::SeasonRow>,
    /// 动画库挂在本作品下的子作品（剧场版、真人版、番外），按分类在 tab 下以卡片展示。
    subworks: Vec<media::SubWorkRow>,
    /// 当前选中的 tab（下标对应 `self.tabs()` 的顺序）。
    active_season: usize,
    /// 当前展示数据的 media item id：单季/特别篇为作品根，多季为当前季行。
    active_item_id: i64,
    /// 当前季同步任务（多季作品按季拉取元数据/评分/演职员）。
    season_task: Option<Task<()>>,
    /// 当前季是否正在同步。
    season_loading: bool,
    /// 当前季同步失败原因。
    season_error: Option<String>,
    /// 演职员表（演员 / 声优）。打开页面时若无缓存就现抓。
    credits: Vec<credits_repo::CreditRow>,
    /// 演职员区的加载提示（抓取中 / 失败原因）。
    credits_hint: Option<String>,
    loading: bool,
    error: Option<String>,
    task: Option<Task<()>>,
    /// 演职员抓取用独立任务，避免和详情加载互相取消。
    credits_task: Option<Task<()>>,
    /// 分集截图下载用独立任务。
    stills_task: Option<Task<()>>,
    /// 评分按需拉取用独立任务。
    rating_task: Option<Task<()>>,
    /// 评分是否正在拉取（详情页显示「评分获取中…」）。
    rating_loading: bool,
    /// 评分拉取失败的原因；非空时在评分处显示「重试」按钮。
    rating_error: Option<String>,
    /// 演职员的缓存状态（决定是否需要重新抓取）。
    credits_status: credits_repo::CreditsStatus,
}

impl DetailPage {
    pub fn new(
        cx: &mut Context<Self>,
        state: AppState,
        nav: Entity<Navigation>,
        media_id: i64,
    ) -> Self {
        // 播放器选择是全局的，任何页面切换后这里都要跟着重绘。
        cx.observe(&state.player, |_, _, cx| cx.notify()).detach();

        let mut page = Self {
            state,
            nav,
            scroll: ScrollHandle::new(),
            episode_scroll: ScrollHandle::new(),
            media_id,
            detail: None,
            episodes: Vec::new(),
            seasons: Vec::new(),
            subworks: Vec::new(),
            active_season: 0,
            active_item_id: media_id,
            season_task: None,
            season_loading: false,
            season_error: None,
            credits: Vec::new(),
            credits_hint: None,
            loading: true,
            error: None,
            task: None,
            credits_task: None,
            stills_task: None,
            rating_task: None,
            rating_loading: false,
            rating_error: None,
            credits_status: credits_repo::CreditsStatus::Missing,
        };
        page.load(cx);
        page
    }

    /// 数据变更或再次进入该详情页时从库里重读，保留当前季 tab 与滚动位置。
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        let media_id = self.media_id;
        self.loading = true;

        self.task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let detail = media::get_detail(&pool, media_id).await?;
                    let episodes = media::list_episodes(&pool, media_id).await?;
                    let credits = credits_repo::list(&pool, media_id).await?;
                    let credits_status = credits_repo::status(&pool, media_id).await?;
                    // 季行与子作品对作品根节点查询（电影本身没有；剧集型子作品也有季）。
                    let (seasons, subworks) = match detail.as_ref() {
                        Some(detail)
                            if !matches!(detail.media_type, MediaType::Season | MediaType::Episode) =>
                        {
                            let seasons = media::list_seasons(&pool, media_id).await?;
                            let subworks = media::list_subworks(&pool, media_id).await?;
                            (seasons, subworks)
                        }
                        _ => (Vec::new(), Vec::new()),
                    };
                    Ok::<_, sqlx::Error>((detail, episodes, credits, credits_status, seasons, subworks))
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                page.loading = false;
                match result {
                    Ok(Ok((detail, episodes, credits, credits_status, seasons, subworks))) => {
                        page.detail = detail;
                        page.episodes = episodes;
                        page.credits = credits;
                        page.credits_status = credits_status;
                        page.seasons = seasons;
                        page.subworks = subworks;
                        page.error = None;
                        // 多季作品每季独立：评分与演职员按当前季同步；
                        // 单季与特别篇沿用根节点按需拉取的流程。
                        if page.multi_season() {
                            page.apply_active_tab(cx);
                        } else {
                            page.active_item_id = page.media_id;
                            // 评分扫描时不拉：进详情页按类型拉一次并缓存。
                            // 动画评分会顺便解析并缓存 bangumi_id，声优表依赖它，
                            // 所以演职员加载排在评分之后（见 load_rating 的回调）。
                            page.load_rating(cx);
                            // 选集卡片要显示截图，缺图的先进后台队列补。
                            page.load_stills(cx);
                        }
                    }
                    Ok(Err(err)) => page.error = Some(format!("读取详情失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        }));
    }

    /// 是否有多个正片季（≥2 个不同的季号）：多季作品每季独立展示。
    fn multi_season(&self) -> bool {
        let mut numbers: Vec<i64> = self
            .seasons
            .iter()
            .filter_map(|season| season.season_number)
            .filter(|number| *number > 0)
            .collect();
        if numbers.is_empty() {
            numbers = self
                .episodes
                .iter()
                .filter_map(|episode| episode.season_number)
                .filter(|number| *number > 0)
                .collect();
        }
        numbers.sort_unstable();
        numbers.dedup();
        numbers.len() >= 2
    }

    /// 详情页顶部的 tab：正片各季、动画子作品分类（剧场版/真人版/番外）、特别篇垫底。
    fn tabs(&self) -> Vec<SeasonTab> {
        if self.seasons.is_empty() && self.subworks.is_empty() {
            // 综艺等没有季行的作品沿用按分集推导的 tab。
            return season_tabs(&self.episodes);
        }
        let mut numbers: Vec<i64> = self
            .seasons
            .iter()
            .filter_map(|season| season.season_number)
            .collect();
        numbers.sort_unstable();
        numbers.dedup();
        let tabs = build_tabs(&numbers, &self.subworks);
        if tabs.is_empty() {
            return season_tabs(&self.episodes);
        }
        tabs
    }

    /// 当前选中的 tab 下标（钳住，避免数据变化后越界）。
    fn active_tab_index(&self, tabs: &[SeasonTab]) -> Option<usize> {
        if tabs.is_empty() {
            return None;
        }
        Some(self.active_season.min(tabs.len() - 1))
    }

    /// 当前 tab 的季号（子作品分类 tab 返回 None）。
    fn current_season_number(&self) -> Option<i64> {
        let tabs = self.tabs();
        let index = self.active_tab_index(&tabs)?;
        match tabs.get(index)?.target {
            TabTarget::Season(number) => Some(number),
            TabTarget::Subworks(_) => None,
        }
    }

    /// 当前选中的是某一正片季且作品多季时，返回该季行。
    fn active_season_row(&self) -> Option<&media::SeasonRow> {
        if !self.multi_season() {
            return None;
        }
        let number = self.current_season_number()?;
        if number <= 0 {
            return None;
        }
        self.seasons
            .iter()
            .find(|season| season.season_number == Some(number))
    }

    /// 切到当前 tab 后刷新它的内容：多季作品按季加载/同步，其余沿用根节点。
    fn apply_active_tab(&mut self, cx: &mut Context<Self>) {
        if !self.multi_season() {
            self.active_item_id = self.media_id;
            self.load_stills(cx);
            return;
        }
        // 特别篇与子作品分类（剧场版等）：没有独立季数据，沿用作品根的评分/演职员。
        let Some(number) = self.current_season_number().filter(|number| *number > 0) else {
            self.active_item_id = self.media_id;
            self.rating_loading = false;
            self.rating_error = None;
            self.season_error = None;
            self.credits_status = credits_repo::CreditsStatus::parse(
                self.detail.as_ref().and_then(|detail| detail.credits_status.as_deref()),
            );
            self.load_rating(cx);
            self.load_credits_rows(self.media_id, cx);
            self.load_stills(cx);
            return;
        };
        let Some(season) = self
            .seasons
            .iter()
            .find(|season| season.season_number == Some(number))
            .cloned()
        else {
            return;
        };
        self.active_item_id = season.id;
        // 清掉上一季的演职员，避免加载新一季期间还显示着旧数据。
        self.credits.clear();
        self.credits_hint = Some("正在获取演职员…".to_owned());
        self.rating_loading = false;
        self.rating_error = None;
        self.season_error = None;
        self.credits_status = credits_repo::CreditsStatus::parse(season.credits_status.as_deref());
        self.load_stills(cx);
        let season_synced_ok = self
            .active_season_row()
            .is_some_and(|season| season.season_synced == crate::scrape::season::SYNCED_OK);
        if season_synced_ok {
            self.season_loading = false;
            self.load_credits_rows(season.id, cx);
            return;
        }
        // 未同步：先拉季信息/评分/演职员，完成后由 sync_season 回调刷新演职员。
        self.sync_season(season, cx);
    }

    /// 从库里读出某个条目已缓存的演职员并补头像。
    fn load_credits_rows(&mut self, item_id: i64, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.credits_hint = Some("正在获取演职员…".to_owned());
        self.credits_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let rows = credits_repo::list(&pool, item_id).await?;
                    let status = credits_repo::status(&pool, item_id).await?;
                    Ok::<_, sqlx::Error>((rows, status))
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                if page.active_item_id != item_id {
                    return;
                }
                if let Ok(Ok((rows, status))) = result {
                    page.credits = rows;
                    page.credits_status = status;
                    page.credits_hint = None;
                    page.load_avatars(cx);
                }
                cx.notify();
            });
        }));
    }

    /// 同步某一季（元数据、图片、评分、演职员）。成功后重新读库刷新界面。
    fn sync_season(&mut self, season: media::SeasonRow, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        let Some(number) = season.season_number else {
            return;
        };
        let bangumi_primary = self.bangumi_primary(Some(&season));
        let input = crate::scrape::season::SeasonInput {
            season_id: season.id,
            season_number: number,
            bangumi_primary,
            parent_id: self.media_id,
            tv_id: detail.tmdb_id,
            parent_title: detail.title.clone(),
            parent_original: detail.original_title.clone(),
            parent_year: detail.year,
            root_bangumi_id: detail.bangumi_id,
        };
        let parent_id = self.media_id;
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        self.season_loading = true;
        self.season_error = None;
        self.credits_hint = Some("正在获取该季信息…".to_owned());

        self.season_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let settings = crate::repository::settings::load_scrape_settings(&pool)
                        .await
                        .map_err(|err| format!("读取配置失败: {err}"))?;
                    crate::scrape::season::sync_season(
                        &pool,
                        &settings,
                        &input,
                        &crate::db::images_dir(),
                    )
                    .await?;
                    let seasons = media::list_seasons(&pool, parent_id)
                        .await
                        .map_err(|err| format!("读取季信息失败: {err}"))?;
                    let root_bangumi_id: Option<i64> = sqlx::query_scalar(
                        "SELECT bangumi_id FROM media_items WHERE id = ?1",
                    )
                    .bind(parent_id)
                    .fetch_optional(&pool)
                    .await
                    .ok()
                    .flatten();
                    Ok::<_, String>((seasons, root_bangumi_id))
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                page.season_loading = false;
                match result {
                    Ok(Ok((seasons, root_bangumi_id))) => {
                        let current = seasons
                            .iter()
                            .find(|row| row.id == season.id)
                            .cloned();
                        page.seasons = seasons;
                        // 同步季时可能把解析出的根 Bangumi 条目 id 写回作品根，同步到本地。
                        if let (Some(detail), Some(id)) = (page.detail.as_mut(), root_bangumi_id) {
                            if detail.bangumi_id.is_none() {
                                detail.bangumi_id = Some(id);
                            }
                        }
                        if page.active_item_id == season.id {
                            if let Some(row) = current {
                                page.rating_error = None;
                                page.season_error = None;
                                page.credits_status = credits_repo::CreditsStatus::parse(
                                    row.credits_status.as_deref(),
                                );
                                page.credits_hint = Some("正在获取演职员…".to_owned());
                                page.load_credits_rows(row.id, cx);
                            }
                        }
                    }
                    Ok(Err(message)) => {
                        if page.active_item_id == season.id {
                            page.credits_hint = Some(message.clone());
                            page.season_error = Some(message.clone());
                            page.rating_error = Some(message);
                        }
                    }
                    Err(err) => {
                        let message = format!("任务失败: {err}");
                        if page.active_item_id == season.id {
                            page.credits_hint = Some(message.clone());
                            page.season_error = Some(message.clone());
                            page.rating_error = Some(message);
                        }
                    }
                }
                cx.notify();
            });
        }));
    }

    /// 补齐当前季缺失的分集截图。
    ///
    /// 只补当前这一季：一季 20 集的图要下载一两秒，先让用户看到手上这季；
    /// 其余季等切过去再补。电影没有分集，直接返回。
    fn load_stills(&mut self, cx: &mut Context<Self>) {
        if self.episodes.is_empty() {
            return;
        }
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        let media_id = self.media_id;
        let tv_id = self.detail.as_ref().and_then(|detail| detail.tmdb_id);
        // 当前 tab 的季号：多季作品的标签里有子作品分类（剧场版等），它们没有分集，
        // 此时不发截图请求。
        let tabs = self.tabs();
        let season = tabs
            .get(self.active_tab_index(&tabs).unwrap_or(0))
            .and_then(|tab| match tab.target {
                TabTarget::Season(number) => Some(number),
                TabTarget::Subworks(_) => None,
            });

        self.stills_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let settings = crate::repository::settings::load_scrape_settings(&pool)
                        .await
                        .map_err(|err| format!("读取配置失败: {err}"))?;
                    if !settings.is_enabled() {
                        return Ok::<_, String>(Vec::new());
                    }
                    let Some(tv_id) = tv_id else {
                        return Ok(Vec::new());
                    };
                    let Some(season) = season else {
                        return Ok(Vec::new());
                    };
                    let client = crate::scrape::tmdb::TmdbClient::new(
                        &settings.token,
                        settings.proxy.as_deref(),
                        &settings.language,
                    );
                    crate::scrape::stills::sync_season(
                        &pool,
                        &client,
                        crate::db::images_dir(),
                        media_id,
                        tv_id,
                        season,
                    )
                    .await
                    .map_err(|err| format!("同步截图失败: {err}"))
                })
                .await;

            let _ = this.update(cx, |page, cx| {
                if let Ok(Ok(rows)) = result {
                    if rows.is_empty() {
                        return;
                    }
                    for (id, still) in rows {
                        if let Some(episode) = page.episodes.iter_mut().find(|e| e.id == id) {
                            episode.still_path = still;
                        }
                    }
                    cx.notify();
                }
            });
        }));
    }

    /// 元数据主源是否为 Bangumi（决定评分、简介覆盖与演职员走 Bangumi 还是 TMDB）：
    /// - 新数据/重扫后的行带 `metadata_source`（作品根与季行各自记录），直接按它判断；
    /// - 存量旧数据 `metadata_source` 为 NULL 时，沿用升级前的规则（动画库根与动画子作品走 Bangumi）。
    /// 每集截图不受此开关影响，始终走 `load_stills` 从 TMDB 获取。
    fn bangumi_primary(&self, season: Option<&media::SeasonRow>) -> bool {
        let Some(detail) = self.detail.as_ref() else {
            return false;
        };
        if let Some(season) = season {
            if let Some(source) = season.metadata_source {
                return source == crate::models::MetadataSource::Bangumi;
            }
        }
        if let Some(source) = detail.metadata_source {
            return source == crate::models::MetadataSource::Bangumi;
        }
        // 旧数据兼容：保持升级前「动画走 Bangumi」的行为，重扫一次后改为按库配置。
        let child_of_anime = detail.parent_media_type == Some(MediaType::Anime);
        if !child_of_anime && detail.parent_id.is_none() {
            return detail.media_type == MediaType::Anime;
        }
        let in_anime = child_of_anime || detail.media_type == MediaType::Anime;
        in_anime && detail.animation.unwrap_or(detail.media_type == MediaType::Anime)
    }

    /// 动画库作品下旧数据的兼容判断：演职员为空时标题用「角色与声优」还是「演员」。
    fn is_anime(&self) -> bool {
        self.bangumi_primary(self.active_season_row())
    }

    /// 按需拉取评分：动画走 Bangumi，其余走 TMDB。
    ///
    /// 已拉取过（ok/empty，或旧数据已有分数）不重复请求，直接读库。
    /// 第一次拉取后把分数、来源与状态写库；之后进页面直接显示缓存。
    /// 完成后统一调度演职员加载：动画声优依赖评分阶段解析出的 bangumi_id。
    fn load_rating(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        if !crate::scrape::rating::needs_fetch(
            detail.rating_status.as_deref(),
            detail.rating,
        ) {
            self.rating_loading = false;
            self.refresh_credits(cx);
            return;
        }

        let media_id = self.media_id;
        let item_id = self.active_item_id;
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        let is_anime = self.bangumi_primary(None);
        let tmdb_id = detail.tmdb_id;
        let tmdb_kind = detail.tmdb_kind.clone();
        let bangumi_id = detail.bangumi_id;
        // 中文标题与原名都作为 Bangumi 搜索候选：译名常与 Bangumi 不一致，
        // 原名往往逐字相同。
        let titles: Vec<String> = std::iter::once(detail.title.clone())
            .chain(detail.original_title.clone())
            .collect();
        let year = detail.year;
        self.rating_loading = true;

        self.rating_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let settings = crate::repository::settings::load_scrape_settings(&pool)
                        .await
                        .map_err(|err| format!("读取配置失败: {err}"))?;
                    let outcome = if is_anime {
                        let client = crate::scrape::bangumi::BangumiClient::new(
                            settings.proxy.as_deref(),
                        );
                        let title_refs: Vec<&str> =
                            titles.iter().map(String::as_str).collect();
                        let outcome = crate::scrape::rating::fetch_bangumi_any(
                            &client, bangumi_id, &title_refs, year, &[2, 6],
                        )
                        .await;
                        // Bangumi 匹配不到条目或没有分数（如剧场版或较新的季）：
                        // 配置了 TMDB 时退回用 TMDB 的条目评分，避免详情页什么都不显示。
                        // 保留已解析出的 bangumi_id，声优表仍可复用。
                        match outcome {
                            Ok(outcome) if outcome.rating.is_none() => {
                                if settings.is_enabled() && tmdb_id.is_some() {
                                    match crate::scrape::rating::fetch_tmdb(
                                        &settings,
                                        tmdb_id,
                                        tmdb_kind.as_deref(),
                                    )
                                    .await
                                    {
                                        Ok(fallback) if fallback.rating.is_some() => {
                                            Ok(crate::scrape::rating::RatingOutcome {
                                                rating: fallback.rating,
                                                source: fallback.source,
                                                bangumi_id: outcome.bangumi_id,
                                            })
                                        }
                                        _ => Ok(outcome),
                                    }
                                } else {
                                    Ok(outcome)
                                }
                            }
                            other => other,
                        }
                    } else {
                        crate::scrape::rating::fetch_tmdb(
                            &settings,
                            tmdb_id,
                            tmdb_kind.as_deref(),
                        )
                        .await
                    };
                    match outcome {
                        Ok(outcome) => {
                            crate::scrape::rating::store(&pool, item_id, &outcome)
                                .await
                                .map_err(|err| format!("写入评分失败: {err}"))?;
                            // 动画的 bangumi_id 缓存挂在作品根节点（评分与声优表共用）。
                            if is_anime && outcome.bangumi_id.is_some() {
                                let _ = crate::scrape::rating::store_bangumi_id(
                                    &pool,
                                    media_id,
                                    outcome.bangumi_id.unwrap_or_default(),
                                )
                                .await;
                            }
                            Ok::<_, String>(Some(outcome))
                        }
                        Err(message) => {
                            let _ =
                                crate::scrape::rating::mark_error(&pool, item_id).await;
                            Err(message)
                        }
                    }
                })
                .await;

            let _ = this.update(cx, |page, cx| {
                page.rating_loading = false;
                match result {
                    Ok(Ok(Some(outcome))) => {
                        page.rating_error = None;
                        if let Some(detail) = page.detail.as_mut() {
                            detail.rating = outcome.rating;
                            detail.rating_source =
                                outcome.source.map(|source| source.as_str().to_owned());
                            detail.rating_status = Some(outcome.status().as_str().to_owned());
                            if outcome.bangumi_id.is_some() {
                                detail.bangumi_id = outcome.bangumi_id;
                            }
                        }
                    }
                    // 成功但没有结果（empty）：不显示错误，也不重试。
                    Ok(Ok(None)) => page.rating_error = None,
                    Ok(Err(message)) => {
                        page.rating_error = Some(message);
                        if let Some(detail) = page.detail.as_mut() {
                            detail.rating_status = Some("error".to_owned());
                        }
                    }
                    Err(err) => {
                        page.rating_error = Some(format!("任务失败: {err}"));
                        if let Some(detail) = page.detail.as_mut() {
                            detail.rating_status = Some("error".to_owned());
                        }
                    }
                }
                // 评分失败不影响页面，照常加载演职员（代理恢复后重试评分也会顺带触发）。
                page.refresh_credits(cx);
                cx.notify();
            });
        }));
    }

    /// 用户在评分失败后手动重试（例如刚打开代理）。
    fn retry_rating(&mut self, cx: &mut Context<Self>) {
        self.rating_error = None;
        if let Some(season) = self.active_season_row().cloned() {
            // 多季作品：重试该季的同步（失败时 season_synced 为错误态）。
            if season.season_synced != crate::scrape::season::SYNCED_OK {
                self.sync_season(season, cx);
                return;
            }
        }
        self.load_rating(cx);
    }

    /// 按缓存状态决定是否重新抓取演职员：缺或上次失败才抓，否则只补头像。
    fn refresh_credits(&mut self, cx: &mut Context<Self>) {
        let needs_credits = matches!(
            self.credits_status,
            credits_repo::CreditsStatus::Missing | credits_repo::CreditsStatus::Error
        );
        if needs_credits {
            self.load_credits(cx);
        } else {
            self.load_avatars(cx);
        }
    }

    fn load_credits(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        let active_season_id = self
            .active_season_row()
            .filter(|season| season.season_synced != crate::scrape::season::SYNCED_OK)
            .map(|season| season.id);
        if let Some(season_id) = active_season_id {
            if let Some(season) = self.seasons.iter().find(|s| s.id == season_id).cloned() {
                self.sync_season(season, cx);
                return;
            }
        }
        let bangumi_primary = self.bangumi_primary(self.active_season_row());
        let active_bangumi_id = self
            .active_season_row()
            .and_then(|season| season.bangumi_id)
            .or(detail.bangumi_id);
        let tmdb_id = self
            .active_season_row()
            .and_then(|_| None)
            .or(detail.tmdb_id);
        let kind = match detail.tmdb_kind.as_deref() {
            Some("movie") => Some(crate::scrape::tmdb::TmdbKind::Movie),
            Some("tv") => Some(crate::scrape::tmdb::TmdbKind::Tv),
            _ => None,
        };
        let cached_bangumi_id = active_bangumi_id;
        let titles: Vec<String> = std::iter::once(detail.title.clone())
            .chain(detail.original_title.clone())
            .collect();
        let year = self
            .active_season_row()
            .and_then(|season| season.year)
            .or(detail.year);
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        let media_id = self.active_item_id;

        self.credits_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let settings = crate::repository::settings::load_scrape_settings(&pool)
                        .await
                        .map_err(|err| format!("读取配置失败: {err}"))?;
                    // 非 Bangumi 主源走 TMDB 演员表，未配置令牌时跳过。
                    if !bangumi_primary && !settings.is_enabled() {
                        return Ok::<_, String>(None);
                    }

                    let fetched: Result<Vec<crate::scrape::credits::CreditEntry>, String> =
                        if bangumi_primary {
                            let client = crate::scrape::bangumi::BangumiClient::new(
                                settings.proxy.as_deref(),
                            );
                            let title_refs: Vec<&str> =
                                titles.iter().map(String::as_str).collect();
                            let resolved = crate::scrape::rating::resolve_bangumi_subject_any(
                                &client,
                                cached_bangumi_id,
                                &title_refs,
                                year,
                                &[2, 6],
                            )
                            .await?;
                            let fetch_tmdb_credits = || async {
                                if !settings.is_enabled() {
                                    return Ok(Vec::new());
                                }
                                let Some((tmdb_id, kind)) = tmdb_id.zip(kind) else {
                                    return Ok(Vec::new());
                                };
                                let tmdb = crate::scrape::tmdb::TmdbClient::new(
                                    &settings.token,
                                    settings.proxy.as_deref(),
                                    &settings.language,
                                );
                                crate::scrape::credits::fetch_credits(&tmdb, kind, tmdb_id).await
                            };
                            match resolved {
                                Some(subject) => {
                                    if cached_bangumi_id.is_none() {
                                        let _ = crate::scrape::rating::store_bangumi_id(
                                            &pool, media_id, subject.id,
                                        )
                                        .await;
                                    }
                                    crate::scrape::credits::fetch_bangumi_credits_for_subject(
                                        &client, subject.id,
                                    )
                                    .await
                                }
                                // Bangumi 没有对应条目：有 TMDB 时退回 TMDB 演员表。
                                None => fetch_tmdb_credits().await,
                            }
                        } else {
                            let Some((tmdb_id, kind)) = tmdb_id.zip(kind) else {
                                credits_repo::set_status(
                                    &pool,
                                    media_id,
                                    credits_repo::CreditsStatus::Empty,
                                )
                                .await
                                .map_err(|err| format!("写入状态失败: {err}"))?;
                                return Ok(None);
                            };
                            let client = crate::scrape::tmdb::TmdbClient::new(
                                &settings.token,
                                settings.proxy.as_deref(),
                                &settings.language,
                            );
                            crate::scrape::credits::fetch_credits(&client, kind, tmdb_id)
                                .await
                        };

                    match fetched {
                        Ok(entries) => {
                            let status = if entries.is_empty() {
                                credits_repo::CreditsStatus::Empty
                            } else {
                                credits_repo::CreditsStatus::Ok
                            };
                            credits_repo::replace(&pool, media_id, &entries, status)
                                .await
                                .map_err(|err| format!("写入演职员失败: {err}"))?;
                            let rows = credits_repo::list(&pool, media_id)
                                .await
                                .map_err(|err| format!("读取演职员失败: {err}"))?;
                            Ok(Some(rows))
                        }
                        Err(message) => {
                            let _ = credits_repo::set_status(
                                &pool,
                                media_id,
                                credits_repo::CreditsStatus::Error,
                            )
                            .await;
                            Err(format!("演职员获取失败: {message}"))
                        }
                    }
                })
                .await;

            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(rows)) => {
                        page.credits_status = match &rows {
                            Some(rows) if !rows.is_empty() => credits_repo::CreditsStatus::Ok,
                            _ => credits_repo::CreditsStatus::Empty,
                        };
                        if let Some(rows) = rows {
                            page.credits = rows;
                        }
                        page.credits_hint = None;
                        page.load_avatars(cx);
                    }
                    Ok(Err(message)) => {
                        if page.credits.is_empty() {
                            page.credits_hint = Some(message);
                        }
                    }
                    Err(err) => {
                        if page.credits.is_empty() {
                            page.credits_hint = Some(format!("任务失败: {err}"));
                        }
                    }
                }
                cx.notify();
            });
        }));
    }

    /// 补下载还没落地的人物头像与角色立绘（Bangumi 动画）。
    ///
    /// 名字与角色由 `load_credits` 写好，页面上立刻就能显示；这里只把缺的
    /// 图补上，下完再刷新一次界面。已经下过的会被跳过，反复进同一部作品
    /// 不会重复请求。
    fn load_avatars(&mut self, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        let media_id = self.active_item_id;

        self.credits_task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move {
                    let pending = credits_repo::pending_avatars(&pool, media_id)
                        .await
                        .map_err(|err| format!("查询缺失头像失败: {err}"))?;
                    let pending_characters = credits_repo::pending_character_images(&pool, media_id)
                        .await
                        .map_err(|err| format!("查询缺失角色图失败: {err}"))?;
                    if pending.is_empty() && pending_characters.is_empty() {
                        return Ok::<_, String>(None);
                    }

                    let settings = crate::repository::settings::load_scrape_settings(&pool)
                        .await
                        .map_err(|err| format!("读取配置失败: {err}"))?;
                    let tmdb = settings.is_enabled().then(|| {
                        crate::scrape::tmdb::TmdbClient::new(
                            &settings.token,
                            settings.proxy.as_deref(),
                            &settings.language,
                        )
                    });
                    let has_bangumi = !pending_characters.is_empty()
                        || pending.iter().any(|person| person.source == "bangumi");
                    let bangumi = has_bangumi.then(|| {
                        crate::scrape::bangumi::BangumiClient::new(settings.proxy.as_deref())
                    });
                    let image_dir = crate::db::images_dir();

                    // 并发下载，4 路是实测下来不掉图的并发度。
                    let jobs = pending.into_iter().map(|person| {
                        let tmdb = tmdb.clone();
                        let bangumi = bangumi.clone();
                        let image_dir = image_dir.clone();
                        async move {
                            let path = crate::scrape::credits::download_person_avatar(
                                tmdb.as_ref(),
                                bangumi.as_ref(),
                                &image_dir,
                                &person.source,
                                person.person_id,
                                &person.name,
                                &person.image_url,
                            )
                            .await;
                            (person.person_id, path)
                        }
                    });
                    let results = crate::scrape::credits::concurrent_map(
                        jobs,
                        crate::scrape::credits::CONCURRENCY,
                    )
                    .await;

                    for (person_id, path) in results {
                        match path {
                            Some(path) => {
                                let _ = credits_repo::set_avatar(&pool, person_id, &path).await;
                            }
                            None => {
                                let _ = credits_repo::mark_avatar_failed(&pool, person_id).await;
                            }
                        }
                    }

                    // 角色立绘（Bangumi 动画）：与头像分开存，不裁成正方形。
                    let jobs = pending_characters.into_iter().map(|character| {
                        let bangumi = bangumi.clone();
                        let image_dir = image_dir.clone();
                        async move {
                            let path = crate::scrape::credits::download_character_image(
                                bangumi.as_ref(),
                                &image_dir,
                                character.character_id,
                                &character.name,
                                &character.image_url,
                            )
                            .await;
                            (character.character_id, path)
                        }
                    });
                    let results = crate::scrape::credits::concurrent_map(
                        jobs,
                        crate::scrape::credits::CONCURRENCY,
                    )
                    .await;
                    for (character_id, path) in results {
                        match path {
                            Some(path) => {
                                let _ =
                                    credits_repo::set_character_image(&pool, character_id, &path)
                                        .await;
                            }
                            None => {
                                let _ = credits_repo::mark_character_image_failed(
                                    &pool,
                                    character_id,
                                )
                                .await;
                            }
                        }
                    }

                    credits_repo::list(&pool, media_id)
                        .await
                        .map(Some)
                        .map_err(|err| format!("读取演职员失败: {err}"))
                })
                .await;

            let _ = this.update(cx, |page, cx| {
                if page.active_item_id != media_id {
                    return;
                }
                if let Ok(Ok(Some(rows))) = result {
                    page.credits = rows;
                    cx.notify();
                }
            });
        }));
    }

    /// 重新抓取（失败后页面上提供的重试入口）。
    /// 多季作品重试未同步成功的季；否则没有演员表就重抓，已有表只补头像。
    fn retry_credits(&mut self, cx: &mut Context<Self>) {
        self.credits_hint = Some("正在重试…".to_owned());
        if let Some(season) = self.active_season_row().cloned() {
            if season.season_synced != crate::scrape::season::SYNCED_OK {
                self.sync_season(season, cx);
                return;
            }
        }
        if self.credits.is_empty() {
            self.load_credits(cx);
        } else {
            self.load_avatars(cx);
        }
    }

    /// 播放主文件。WebDAV 库先换取直链，再交给当前选中的播放器。
    fn play(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        let Some(path) = detail.file_path.clone() else {
            return;
        };
        let media_id = detail.id;
        let request = crate::player::PlayRequest {
            path,
            subtitle_path: detail.subtitle_path.clone(),
            storage_type: detail.storage_type,
            webdav_username: detail.webdav_username.clone(),
            webdav_password: detail.webdav_password.clone(),
        };
        self.record_watch(media_id, cx);
        self.spawn_play(request, cx);
    }

    /// 播放分集。
    fn play_episode(&mut self, episode_id: i64, cx: &mut Context<Self>) {
        let Some(row) = self.episodes.iter().find(|row| row.id == episode_id) else {
            return;
        };
        let Some(path) = row.file_path.clone() else {
            return;
        };
        let request = crate::player::PlayRequest {
            path,
            subtitle_path: row.subtitle_path.clone(),
            storage_type: row.storage_type.unwrap_or_default(),
            webdav_username: row.webdav_username.clone(),
            webdav_password: row.webdav_password.clone(),
        };
        self.record_watch(episode_id, cx);
        self.spawn_play(request, cx);
    }

    /// 记录最近观看时间（供首页「最近观看」与最近观看页使用）。
    fn record_watch(&self, item_id: i64, cx: &mut Context<Self>) {
        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        cx.spawn(async move |_, _| {
            let _ = rt
                .spawn(async move {
                    let _ = media::mark_watched(&pool, item_id).await;
                })
                .await;
        })
        .detach();
    }

    /// 切换全局播放器并写入设置表。
    fn select_player(&mut self, player: Player, cx: &mut Context<Self>) {
        if self.state.player.read(cx).player() == player {
            return;
        }
        self.state.player.update(cx, |state, cx| state.set(player, cx));

        let pool = self.state.pool.clone();
        let rt = self.state.rt.clone();
        cx.spawn(async move |_, _| {
            let _ = rt
                .spawn(async move {
                    crate::repository::settings::set(
                        &pool,
                        crate::repository::settings::PLAYER,
                        player.key(),
                    )
                    .await
                })
                .await;
        })
        .detach();
    }

    /// 异步换取直链并拉起播放器。
    fn spawn_play(&mut self, request: crate::player::PlayRequest, cx: &mut Context<Self>) {
        let rt = self.state.rt.clone();
        let player = self.state.player.read(cx).player();
        self.error = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = rt
                .spawn(async move { crate::player::resolve_and_play(request, player).await })
                .await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(Ok(())) => page.error = None,
                    Ok(Err(err)) => page.error = Some(format!("播放失败: {err}")),
                    Err(err) => page.error = Some(format!("任务失败: {err}")),
                }
                cx.notify();
            });
        }));
    }

    fn render_hero(&self, detail: &MediaDetail, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        // 多季作品：当前选中的正片季独立展示自己的背景图、简介、年份、评分与季名。
        let season_view = self.active_season_row();
        let backdrop = season_view
            .and_then(|season| season.backdrop_path.clone())
            .filter(|path| !path.is_empty())
            .or_else(|| detail.backdrop_path.clone().filter(|path| !path.is_empty()));
        let fallback_poster = season_view
            .and_then(|season| season.poster_path.clone())
            .filter(|path| !path.is_empty());
        let poster = backdrop
            .or_else(|| fallback_poster)
            .or_else(|| detail.poster_path.clone().filter(|path| !path.is_empty()))
            .map(PathBuf::from);
        let has_file = detail.file_path.is_some();

        let background = match poster {
            Some(path) => img(path)
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            None => div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .bg(colors.muted)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(IconName::Film)
                        .size(px(72.0))
                        .text_color(colors.muted_foreground),
                )
                .into_any_element(),
        };

        let overlay = div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(linear_gradient(
                180.0,
                linear_color_stop(colors.background.opacity(0.0), 0.25),
                linear_color_stop(colors.background, 0.75),
            ));

        let muted_text = |text: String| {
            div()
                .text_sm()
                .text_color(colors.muted_foreground)
                .child(text)
                .into_any_element()
        };

        let mut meta: Vec<AnyElement> = Vec::new();
        // 评分与加载状态：多季作品看当前季行，其余看作品根节点。
        let (rating, rating_source, rating_loading, rating_error) = match season_view {
            Some(season) => (
                season.rating,
                season.rating_source.as_deref(),
                self.season_loading,
                self.season_error.as_ref().or(self.rating_error.as_ref()),
            ),
            None => (
                detail.rating,
                detail.rating_source.as_deref(),
                self.rating_loading,
                self.rating_error.as_ref(),
            ),
        };
        // 评分：来源品牌图标（TMDB / Bangumi）+ 分数，拉取中显示占位。
        if let Some(rating) = rating {
            let source = rating_source.unwrap_or_default();
            let mut badge = div().flex().flex_row().items_center().gap_1();
            if let Some(icon) = crate::views::widgets::rating_source_icon(source) {
                badge = badge.child(
                    img(icon)
                        .w(px(16.0))
                        .h(px(16.0))
                        .rounded(px(3.0))
                        .object_fit(ObjectFit::Contain),
                );
            }
            meta.push(
                badge
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.success)
                            .child(format!("{rating:.1}")),
                    )
                    .into_any_element(),
            );
        } else if rating_loading {
            meta.push(muted_text("获取评分中…".to_owned()));
        } else if rating_error.is_some() {
            meta.push(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(colors.danger)
                            .child("评分获取失败"),
                    )
                    .child(
                        Button::new("retry-rating")
                            .outline()
                            .small()
                            .label("重试")
                            .on_click(cx.listener(|this, _, _, cx| this.retry_rating(cx))),
                    )
                    .into_any_element(),
            );
        }
        let year = season_view
            .and_then(|season| season.year)
            .or(detail.year);
        if let Some(year) = year {
            meta.push(muted_text(year.to_string()));
        }
        if let Some(duration) = detail.duration {
            meta.push(muted_text(format_duration_long(duration)));
        }
        if let (Some(width), Some(height)) = (detail.width, detail.height) {
            meta.push(muted_text(format!("{width}x{height}")));
        }
        if let Some(size) = detail.size {
            meta.push(muted_text(format_size(size)));
        }
        if let Some(format) = &detail.format {
            meta.push(muted_text(format.to_uppercase()));
        }

        let overview = season_view
            .and_then(|season| season.overview.clone())
            .or_else(|| detail.overview.clone())
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "暂无简介".to_owned());

        // 季名（多季作品）：显示在标题上方，如「第 2 季 · 中二病也要谈恋爱！恋」。
        let season_subtitle = season_view.and_then(|season| {
            let number = season.season_number?;
            if number <= 0 {
                return None;
            }
            Some(match season.season_name.as_deref().map(str::trim).filter(|name| !name.is_empty()) {
                Some(name) => format!("第 {number} 季 · {name}"),
                None => format!("第 {number} 季"),
            })
        });

        let current_player = self.state.player.read(cx).player();
        // 图标放进按钮里并固定尺寸，切换播放器时按钮宽度不变，标题和元信息不会跟着移动。
        let player_icon: AnyElement = match current_player.icon() {
            Some(path) => img(path)
                .w(px(18.0))
                .h(px(18.0))
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            None => Icon::new(IconName::Play).size(px(18.0)).into_any_element(),
        };

        let weak = cx.entity().downgrade();
        let controls: AnyElement = if has_file {
            // 单文件（电影/剧场版）：拆分按钮——左半边直接播放，
            // 右半边换播放器，外观与剧集页的播放器选择一致。
            DropdownButton::new("play-split")
                .outline()
                .w(px(200.0))
                .button(
                    Button::new("play")
                        .flex_1()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(player_icon)
                                .child("播放"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.play(cx))),
                )
                .dropdown_menu(move |menu, _window, _cx| {
                    build_player_menu(weak.clone(), current_player, menu)
                })
                .into_any_element()
        } else {
            // 剧集/动画：上方只有播放器选择，播放走下方选集。
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    Button::new("play-player")
                        .outline()
                        .w(px(200.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(player_icon)
                                .child(current_player.label()),
                        )
                        .dropdown_caret(true)
                        .dropdown_menu(move |menu, _window, _cx| {
                            build_player_menu(weak.clone(), current_player, menu)
                        }),
                )
                .into_any_element()
        };

        let details = div()
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .justify_end()
            .gap_3()
            .pl_8()
            .pr(px(64.0))
            .pb_8()
            .children(season_subtitle.map(|subtitle| {
                div()
                    .text_sm()
                    .text_color(colors.muted_foreground)
                    .child(subtitle)
            }))
            .child(
                div()
                    .text_3xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.foreground)
                    .child(detail.title.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_4()
                    .child(controls)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .flex_wrap()
                            .gap_4()
                            .children(meta),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .body_medium()
                    .text_color(colors.muted_foreground)
                    .line_clamp(3)
                    .child(overview),
            );

        div()
            .relative()
            .w_full()
            .h(px(460.0))
            .flex_none()
            .overflow_hidden()
            .child(background)
            .child(overlay)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(96.0))
                    .bg(linear_gradient(
                        180.0,
                        linear_color_stop(gpui_kit::hsla(0.0, 0.0, 0.0, 0.42), 0.0),
                        linear_color_stop(gpui_kit::hsla(0.0, 0.0, 0.0, 0.0), 1.0),
                    )),
            )
            .child(details)
            .into_any_element()
    }

    /// 页面底部的文件信息：文件名一行、所在目录一行。
    ///
    /// 扫描漏掉或搜刮失败时，用户需要知道这条记录对应磁盘上的哪个文件。
    /// 放在最底部 + 细分割线，不干扰正文阅读，但需要时随时能找到。
    fn render_file_info(&self, detail: &MediaDetail, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = cx.theme().colors;

        // 主文件（电影/私人视频）：文件名 + 目录。
        // 剧集本身没有 file_id，只能显示当前 tab 这一季的目录。
        let file_path = detail.file_path.clone().or_else(|| {
            let tabs = self.tabs();
            let active = self.active_tab_index(&tabs)?;
            let season = match tabs.get(active)?.target {
                TabTarget::Season(number) => number,
                TabTarget::Subworks(_) => return None,
            };
            self.episodes
                .iter()
                .filter(|episode| episode.season_number.unwrap_or(0) == season)
                .find_map(|episode| episode.file_path.clone())
        });

        let Some(path) = file_path else {
            return None;
        };

        let file_name = path.rsplit(['/', '\\']).next().unwrap_or(&path).to_owned();
        let directory = directory_of(&path);
        let copy_target = path.clone();

        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .px_8()
                .pt_6()
                .pb_12()
                .border_t_1()
                .border_color(colors.border)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .flex_none()
                                .max_w(px(420.0))
                                .truncate()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .child(file_name),
                        )
                        .child(
                            div()
                                .id("copy-file-path")
                                .flex_none()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .cursor_pointer()
                                .hover(|this| this.text_color(colors.foreground))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                        copy_target.clone(),
                                    ));
                                }))
                                .child("复制路径"),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .whitespace_normal()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .opacity(0.75)
                        .child(directory),
                )
                .into_any_element(),
        )
    }

    /// 选集区：横向滚动的卡片，每张带一集截图。
    ///
    /// 之前是竖排文字列表，一季 200 集就要滚很久，也看不出每集是什么内容。
    /// 改成横向卡片后一屏能看到 4～5 张截图，扫一眼就知道演到哪儿了。
    ///
    /// 动画子作品分类 tab（剧场版等）改为展示该类作品的海报卡片网格。
    /// 没有分集（电影、私人视频）且没有子作品时返回 None，不占用空间。
    fn render_episodes(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tabs = self.tabs();
        if tabs.is_empty() {
            return None;
        }
        let active = self.active_tab_index(&tabs)?;
        let colors = cx.theme().colors;
        let active_tab = tabs.get(active)?;
        if let TabTarget::Subworks(category) = active_tab.target {
            return Some(self.render_subworks_section(&tabs, active, category, cx));
        }
        let TabTarget::Season(season) = active_tab.target else {
            return None;
        };
        // 单季且没有子作品、没有特别篇时不必显示 tab 栏；没有分集（仅剧场版合集）也要能点 tab。
        if self.episodes.is_empty() && tabs.len() <= 1 {
            return None;
        }

        // 只渲染当前 tab 的那一季；特别篇（season 0）与无季号的分集同组。
        let visible: Vec<&media::EpisodeRow> = self
            .episodes
            .iter()
            .filter(|episode| episode.season_number.unwrap_or(0) == season)
            .collect();

        // 横向滚动容器：一屏放 4～5 张，比竖排列表好扫。
        let mut card_row = div().flex().flex_row().gap_3().flex_none();
        for episode in visible.iter() {
            card_row = card_row.child(self.render_episode_card(episode, colors, cx));
        }

        let cards = div()
            .id("episode-strip")
            .flex()
            .flex_row()
            .overflow_x_hidden()
            .track_scroll(&self.episode_scroll)
            .child(card_row);

        // 季 tab 与翻页箭头同一行：滚轮不再横向滚动选集，翻页靠箭头。
        // gpui 偏移约定：越往右滚越负，范围 [-max, 0]。
        let offset = self.episode_scroll.offset().x;
        let max = f32::from(self.episode_scroll.max_offset().x);
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .children(self.render_season_tabs(&tabs, active, cx))
            .child(div().flex_1())
            .child(self.page_button(
                "ep-prev",
                IconName::ChevronLeft,
                offset < px(0.0),
                -1.0,
                colors,
                cx,
            ))
            .child(self.page_button(
                "ep-next",
                IconName::ChevronRight,
                offset > px(-max),
                1.0,
                colors,
                cx,
            ));

        Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .px_8()
                .pt_8()
                .child(header)
                .when(!self.episodes.is_empty(), |this| this.child(cards))
                .into_any_element(),
        )
    }

    /// 子作品分类区（剧场版/真人版/番外）：tab 栏下方用海报卡片网格展示该分类的作品，
    /// 点击卡片进入各自的详情页。
    fn render_subworks_section(
        &self,
        tabs: &[SeasonTab],
        active: usize,
        category: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let mut grid = div().flex().flex_row().flex_wrap().gap_4();
        for subwork in self
            .subworks
            .iter()
            .filter(|subwork| subwork_category(subwork) == category)
        {
            grid = grid.child(self.render_subwork_card(subwork, colors));
        }

        div()
            .flex()
            .flex_col()
            .gap_3()
            .px_8()
            .pt_8()
            .children(self.render_season_tabs(tabs, active, cx))
            .child(grid)
            .into_any_element()
    }

    /// 子作品卡片：2:3 海报 + 标题 + 年份，点击进入详情页。
    fn render_subwork_card(
        &self,
        subwork: &media::SubWorkRow,
        colors: gpui_kit::component::ThemeColor,
    ) -> AnyElement {
        let id = subwork.id;
        let nav = self.nav.clone();
        let poster = subwork
            .poster_thumb_path
            .clone()
            .or_else(|| subwork.poster_path.clone())
            .filter(|path| !path.is_empty())
            .map(PathBuf::from);

        let visual: AnyElement = match poster {
            Some(path) => img(path)
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .object_fit(ObjectFit::Cover)
                .rounded_lg()
                .into_any_element(),
            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(IconName::Film)
                        .size(px(32.0))
                        .text_color(colors.muted_foreground),
                )
                .into_any_element(),
        };

        let mut card = div()
            .id(("subwork", id as u64))
            .w(px(150.0))
            .flex_none()
            .flex()
            .flex_col()
            .gap_1p5()
            .cursor_pointer()
            .hover(|this| this.opacity(0.88))
            .on_click(move |_, _, cx| {
                nav.update(cx, |nav, cx| nav.go(crate::nav::Route::Detail(id), cx));
            })
            .child(
                div()
                    .relative()
                    .w_full()
                    .aspect_ratio(2.0 / 3.0)
                    .rounded_lg()
                    .overflow_hidden()
                    .bg(colors.muted)
                    .child(visual)
                    .when_some(subwork.rating, |this, rating| {
                        this.child(
                            div()
                                .absolute()
                                .right(px(8.0))
                                .bottom(px(8.0))
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded_sm()
                                .bg(gpui_kit::hsla(0., 0., 0., 0.6))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(gpui_kit::hsla(0., 0., 1., 1.))
                                .child(format!("{rating:.1}")),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .line_clamp(2)
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.foreground)
                    .child(subwork.title.clone()),
            );
        if let Some(year) = subwork.year {
            card = card.child(
                div()
                    .w_full()
                    .truncate()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(year.to_string()),
            );
        }
        card.into_any_element()
    }

    /// 选集区的小圆箭头：点一下翻一页（一屏宽）。
    fn page_button(
        &self,
        id: &'static str,
        icon: IconName,
        enabled: bool,
        direction: f32,
        colors: gpui_kit::component::ThemeColor,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .size(px(28.0))
            .flex_none()
            .rounded_full()
            .border_1()
            .border_color(colors.border)
            .flex()
            .items_center()
            .justify_center()
            .when(enabled, |this| {
                this.cursor_pointer()
                    .hover(|this| this.bg(colors.list_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.page_episodes(direction, cx);
                    }))
            })
            .when(!enabled, |this| this.opacity(0.35))
            .child(Icon::new(icon).size(px(16.0)).text_color(colors.foreground))
            .into_any_element()
    }

    /// 选集卡片翻一页：按容器可见宽度平移，钳在首尾之间。
    fn page_episodes(&mut self, direction: f32, cx: &mut Context<Self>) {
        let page = f32::from(self.episode_scroll.bounds().size.width);
        let max = f32::from(self.episode_scroll.max_offset().x);
        let current = f32::from(self.episode_scroll.offset().x);
        let target = page_target(current, page, max, direction);
        self.episode_scroll
            .set_offset(gpui_kit::point(px(target), px(0.0)));
        cx.notify();
    }

    /// 单集卡片：截图 + 「集号. 标题」一行。
    fn render_episode_card(
        &self,
        episode: &media::EpisodeRow,
        colors: gpui_kit::component::ThemeColor,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let episode_id = episode.id;
        let playable = episode.file_path.is_some();
        let title = match episode.episode_number {
            Some(number) => format!("{number}. {}", episode.title),
            None => episode.title.clone(),
        };

        // 优先本地截图；没有就退成占位块，不让卡片高度塌下去。
        // 同时校验文件是否还在——缓存目录可能被系统清理过。
        let still = episode
            .still_path
            .clone()
            .filter(|path| crate::scrape::stills::is_cached(path))
            .map(PathBuf::from);

        let thumbnail: AnyElement = match still {
            Some(path) => img(path)
                .size_full()
                .object_fit(ObjectFit::Cover)
                .rounded_md()
                .into_any_element(),
            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(colors.muted)
                .child(
                    Icon::new(IconName::Film)
                        .size(px(22.0))
                        .text_color(colors.muted_foreground),
                )
                .into_any_element(),
        };

        let card = div()
            .id(("episode", episode_id as u64))
            .w(px(208.0))
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .p_1p5()
            .rounded_lg()
            .when(playable, |this| {
                this.cursor_pointer().hover(|this| this.bg(colors.list_hover))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.play_episode(episode_id, cx);
            }))
            .child(
                // 16:9 是剧集的常见画幅，截图按这个比例裁。
                div()
                    .w_full()
                    .aspect_ratio(16.0 / 9.0)
                    .rounded_md()
                    .overflow_hidden()
                    .child(thumbnail),
            )
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_sm()
                    .text_color(colors.foreground)
                    .child(title),
            );

        card.into_any_element()
    }

    /// 季 tab 栏：只有一季时返回空，避免多出一行无意义的按钮。
    ///
    /// 正片各季与子作品分类（剧场版/真人版/番外）都在页内切换，
    /// 子作品卡片在下方展示，点击卡片才跳转到各自的详情页。
    fn render_season_tabs(
        &self,
        tabs: &[SeasonTab],
        active: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if tabs.len() <= 1 {
            return None;
        }

        let bar = TabBar::new("season-tabs")
            .underline()
            .menu(true)
            .max_width(px(220.0))
            .selected_index(active)
            .children(tabs.iter().map(|tab| Tab::new().label(tab.label.clone())))
            .on_click(cx.listener(move |this, index: &usize, _, cx| {
                if this.active_season == *index {
                    return;
                }
                this.active_season = *index;
                // 切换后卡片/选集要从头看，否则停在上一季/上一类的滚动位置会很怪。
                this.episode_scroll
                    .set_offset(gpui_kit::point(px(0.0), px(0.0)));
                // 多季作品：切到该季就刷新它的海报/背景/评分/演职员；
                // 单季与特别篇/子作品分类沿用根节点数据，只需补这一季的截图。
                this.apply_active_tab(cx);
                cx.notify();
            }));

        Some(bar.into_any_element())
    }

    /// 演职员表：电影/剧集显示演员，动画显示声优。
    ///
    /// 数据来源见 `scrape::credits`。抓取中或失败时给出可操作提示，
    /// 而不是留一片空白——否则用户分不清「这部片子没有演员」和「请求挂了」。
    fn render_actors(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let is_anime = if self.credits.is_empty() {
            self.is_anime()
        } else {
            // 以实际是否有角色立绘数据为准：三次元 Bangumi 演员没有角色立绘，标题显示「演员」。
            self.credits.iter().any(|credit| credit.character_ref_id.is_some())
        };
        let title = if is_anime { "角色与声优" } else { "演员" };

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.foreground)
                    .child(title),
            )
            .children(
                (!self.credits.is_empty())
                    .then(|| {
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child(format!("主要 {} 人", self.credits.len()))
                    }),
            );

        let body: AnyElement = if !self.credits.is_empty() {
            self.render_credit_grid(colors, cx)
        } else if let Some(hint) = self.credits_hint.clone() {
            let failed = !hint.contains("正在");
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .w_full()
                .min_w(px(0.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_sm()
                        .text_color(if failed { colors.danger } else { colors.muted_foreground })
                        .child(hint),
                )
                .children(failed.then(|| {
                    Button::new("retry-credits")
                        .outline()
                        .flex_shrink_0()
                        .label("重试")
                        .on_click(cx.listener(|this, _, _, cx| this.retry_credits(cx)))
                }))
                .into_any_element()
        } else {
            div()
                .text_sm()
                .text_color(colors.muted_foreground)
                .child("暂无演职员信息")
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .gap_4()
            .px_8()
            .pt_8()
            .child(header)
            .child(body)
            .into_any_element()
    }

    /// 演职员网格。有角色立绘数据的是「角色 + 声优」组合卡；
    /// 其余（TMDB 演员、Bangumi 三次元演员）显示头像网格。
    fn render_credit_grid(
        &self,
        colors: gpui_kit::component::ThemeColor,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        if self
            .credits
            .iter()
            .any(|credit| credit.character_ref_id.is_some())
        {
            return self.render_anime_credit_grid(colors);
        }
        let mut grid = div().flex().flex_row().flex_wrap().gap_4();
        let avatar_size = 112.0_f32;
        let radius = px(10.0);
        for (index, credit) in self.credits.iter().enumerate() {
            let avatar_src = credit
                .image_path
                .clone()
                .filter(|path| !path.is_empty())
                .map(PathBuf::from);
            // 方形头像 + 小圆角。aspect_square 必须显式声明，否则 gpui 会
            // 按原图比例（185x278）布局，图片会比容器高、底部被裁掉。
            let avatar = match avatar_src {
                Some(path) => img(path)
                    .size(px(avatar_size))
                    .aspect_square()
                    .flex_shrink_0()
                    .object_fit(ObjectFit::Cover)
                    .rounded(radius)
                    .into_any_element(),
                None => div()
                    .size(px(avatar_size))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(radius)
                    .bg(colors.muted)
                    .child(
                        Icon::new(IconName::User)
                            .size(px(40.0))
                            .text_color(colors.muted_foreground),
                    )
                    .into_any_element(),
            };

            let character = credit
                .character
                .clone()
                .filter(|value| !value.trim().is_empty());

            let mut card = div()
                .id(("credit", index))
                .w(px(avatar_size))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .size(px(avatar_size))
                        .flex_shrink_0()
                        .rounded(radius)
                        .overflow_hidden()
                        .child(avatar),
                )
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.foreground)
                        .child(credit.name.clone()),
                );

            // 动画是「声优 → 角色」，电影是「演员 → 角色」，措辞统一用「饰」。
            if let Some(character) = character {
                card = card.child(
                    div()
                        .w_full()
                        .truncate()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child(format!("饰 {character}")),
                );
            }

            grid = grid.child(card);
        }
        grid.into_any_element()
    }

    /// 动画（Bangumi）演职员：角色卡网格。
    ///
    /// 每张卡是「角色立绘 + 角色名 + 定位 + CV 声优名」，贴近 Bangumi 的
    /// 角色介绍样式：只展示角色图，声优以 `CV xxx` 文字标注。
    fn render_anime_credit_grid(
        &self,
        colors: gpui_kit::component::ThemeColor,
    ) -> AnyElement {
        let mut grid = div().flex().flex_row().flex_wrap().gap_4();
        let card_w = 104.0_f32;
        let image_w = 88.0_f32;
        let image_h = 118.0_f32;
        let radius = px(8.0);

        for (index, credit) in self.credits.iter().enumerate() {
            let character_src = credit
                .character_image_path
                .clone()
                .filter(|path| !path.is_empty())
                .map(PathBuf::from);
            let visual = match character_src {
                Some(path) => img(path)
                    .w(px(image_w))
                    .h(px(image_h))
                    .flex_shrink_0()
                    .object_fit(ObjectFit::Cover)
                    .rounded(radius)
                    .into_any_element(),
                None => div()
                    .w(px(image_w))
                    .h(px(image_h))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(radius)
                    .bg(colors.muted)
                    .child(
                        Icon::new(IconName::User)
                            .size(px(32.0))
                            .text_color(colors.muted_foreground),
                    )
                    .into_any_element(),
            };

            let character_name = credit
                .character
                .clone()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_default();
            let mut card = div()
                .id(("anime-credit", index))
                .w(px(card_w))
                .flex()
                .flex_col()
                .gap_1()
                .child(visual)
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.primary)
                        .child(character_name),
                );
            if let Some(relation) = credit
                .character_relation
                .clone()
                .filter(|value| !value.trim().is_empty())
            {
                card = card.child(
                    div()
                        .w_full()
                        .truncate()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child(relation),
                );
            }
            if !credit.name.trim().is_empty() {
                card = card.child(
                    div()
                        .w_full()
                        .truncate()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child(format!("CV {}", credit.name)),
                );
            }
            grid = grid.child(card);
        }
        grid.into_any_element()
    }
}

impl Render for DetailPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let tokens = theme::tokens();
        let nav = self.nav.clone();

        let back_button = div()
            .id("detail-back")
            .absolute()
            .top(px(16.0))
            .left(px(16.0))
            .w(px(40.0))
            .h(px(40.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(theme::shape::FULL))
            .bg(gpui_kit::hsla(0.0, 0.0, 0.0, 0.38))
            .text_color(gpui_kit::hsla(0.0, 0.0, 1.0, 1.0))
            .cursor_pointer()
            .hover(|style| style.bg(gpui_kit::hsla(0.0, 0.0, 0.0, 0.56)))
            .active(|style| style.bg(gpui_kit::hsla(0.0, 0.0, 0.0, 0.68)))
            .tooltip(|window, cx| {
                gpui_kit::component::tooltip::Tooltip::new("返回").build(window, cx)
            })
            .on_click(move |_, _, cx| {
                nav.update(cx, |nav, cx| nav.back(cx));
            })
            .child(Icon::new(IconName::ArrowLeft).size(px(20.0)));

        let body = match (&self.detail, self.loading) {
            (Some(detail), _) => div()
                .w_full()
                .flex()
                .flex_col()
                .child(self.render_hero(detail, cx))
                .children(self.render_episodes(cx))
                .child(self.render_actors(cx))
                .children(self.render_file_info(detail, cx))
                .into_any_element(),
            (None, true) => div()
                .w_full()
                .min_h(px(360.0))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .body_medium()
                        .text_color(colors.muted_foreground)
                        .child("加载中…"),
                )
                .into_any_element(),
            (None, false) => div()
                .w_full()
                .min_h(px(360.0))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .body_medium()
                        .text_color(colors.muted_foreground)
                        .child("该条目不存在"),
                )
                .into_any_element(),
        };

        let error = self.error.as_ref().map(|message| {
            div()
                .absolute()
                .top(px(64.0))
                .left(px(16.0))
                .right(px(56.0))
                .p_3()
                .rounded(px(theme::shape::SMALL))
                .bg(tokens.error_container)
                .text_color(tokens.on_error_container)
                .body_medium()
                .child(message.clone())
        });

        div()
            .relative()
            .size_full()
            .bg(colors.background)
            .child(
                div()
                    .relative()
                    .size_full()
                    .child(
                        div()
                            .id("detail-scroll")
                            .size_full()
                            .track_scroll(&self.scroll)
                            .overflow_y_scroll()
                            .child(body),
                    )
                    .child(vertical_scrollbar(&self.scroll)),
            )
            .child(back_button)
            .children(error)
    }
}

/// 播放器下拉菜单：当前项打勾，点击后切换全局选择。
fn build_player_menu(weak: WeakEntity<DetailPage>, current: Player, menu: PopupMenu) -> PopupMenu {
    let mut menu = menu.min_w(px(180.0));
    for player in Player::ALL {
        let weak = weak.clone();
        menu = menu.item(
            PopupMenuItem::new(player.label())
                .checked(current == player)
                .on_click(move |_, _, cx| {
                    if let Some(page) = weak.upgrade() {
                        page.update(cx, |page, cx| page.select_player(player, cx));
                    }
                }),
        );
    }
    menu
}

/// 取路径的父目录部分（WebDAV URL 与本地路径都适用）。
fn directory_of(path: &str) -> String {
    path.rsplit_once(['/', '\\'])
        .map(|(dir, _)| dir.to_owned())
        .unwrap_or_else(|| path.to_owned())
}

/// 详情页的一个 tab 指向什么：正片某一季，或动画子作品的某个分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabTarget {
    /// 季号；特别篇（season 0 / 无季号）为 0。
    Season(i64),
    /// 子作品分类（剧场版/真人版/番外）；选中后在下方展示该类作品卡片。
    Subworks(&'static str),
}

/// 详情页的一个 tab：一季、特别篇或子作品分类。
#[derive(Debug, Clone)]
struct SeasonTab {
    target: TabTarget,
    label: String,
}

/// 取 tab 的季号（子作品分类 tab 返回 None）。
#[allow(dead_code)]
impl SeasonTab {
    fn season(&self) -> Option<i64> {
        match self.target {
            TabTarget::Season(number) => Some(number),
            TabTarget::Subworks(_) => None,
        }
    }
}

/// 子作品分类的固定展示顺序。
const SUBWORK_CATEGORIES: [&str; 3] = ["剧场版", "真人版", "番外"];

/// 子作品分类名（详情页 tab 用）：
/// - 剧集型子作品（TMDB 归为 tv 的 OVA/特别篇/衍生剧）→「番外」；
/// - 真人电影（TMDB 类型不含 Animation）→「真人版」；
/// - 其余电影（动画剧场版）→「剧场版」。
fn subwork_category(subwork: &media::SubWorkRow) -> &'static str {
    let is_series_like = subwork.tmdb_kind.as_deref() == Some("tv")
        || matches!(
            subwork.media_type,
            MediaType::Series | MediaType::Anime | MediaType::Variety | MediaType::Documentary
        );
    if is_series_like {
        "番外"
    } else if subwork.animation == Some(false) {
        "真人版"
    } else {
        "剧场版"
    }
}

/// 当前作品下存在哪些子作品分类，按固定顺序返回。
fn subwork_categories(subworks: &[media::SubWorkRow]) -> Vec<&'static str> {
    SUBWORK_CATEGORIES
        .into_iter()
        .filter(|category| {
            subworks
                .iter()
                .any(|subwork| subwork_category(subwork) == *category)
        })
        .collect()
}

/// 组装详情页 tab：正片各季、按分类聚合的子作品（剧场版/真人版/番外）、特别篇垫底。
fn build_tabs(season_numbers: &[i64], subworks: &[media::SubWorkRow]) -> Vec<SeasonTab> {
    let mut tabs: Vec<SeasonTab> = Vec::new();
    for number in season_numbers.iter().copied().filter(|number| *number > 0) {
        tabs.push(SeasonTab {
            target: TabTarget::Season(number),
            label: format!("第 {number} 季"),
        });
    }
    for category in subwork_categories(subworks) {
        tabs.push(SeasonTab {
            target: TabTarget::Subworks(category),
            label: category.to_owned(),
        });
    }
    if season_numbers.contains(&0) {
        tabs.push(SeasonTab {
            target: TabTarget::Season(0),
            label: "特别篇".to_owned(),
        });
    }
    tabs
}

/// 把分集按季拆成 tab，按「第 1 季、第 2 季…、特别篇」排序。
///
/// 特别篇（`season_number` 为 0 或空）永远排在最后：它通常是零散特典，
/// 放在第一季前面会让用户一进页面就撞见一堆花絮。
/// 翻页目标偏移。gpui 约定：offset 越滚越负（[-max, 0]），
/// 往右翻一页 = 偏移再减一屏宽；传正数会被 gpui 钳回 0（按钮点了不动）。
fn page_target(current: f32, page: f32, max: f32, direction: f32) -> f32 {
    (current - page * direction).clamp(-max, 0.0)
}

fn season_tabs(episodes: &[media::EpisodeRow]) -> Vec<SeasonTab> {
    let mut counts: BTreeMap<i64, usize> = BTreeMap::new();
    for episode in episodes {
        *counts.entry(episode.season_number.unwrap_or(0)).or_default() += 1;
    }

    let mut tabs: Vec<(i64, SeasonTab)> = counts
        .into_iter()
        .map(|(season, _)| {
            (
                season,
                SeasonTab {
                    target: TabTarget::Season(season),
                    label: if season == 0 {
                        "特别篇".to_owned()
                    } else {
                        format!("第 {season} 季")
                    },
                },
            )
        })
        .collect();

    // 第 1 季、第 2 季……在前，特别篇垫底。
    tabs.sort_by_key(|(season, _)| (*season == 0, *season));
    tabs.into_iter().map(|(_, tab)| tab).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(season: Option<i64>, episode: i64) -> media::EpisodeRow {
        media::EpisodeRow {
            id: episode,
            title: format!("第 {episode} 集"),
            overview: None,
            season_number: season,
            episode_number: Some(episode),
            air_date: None,
            file_path: None,
            subtitle_path: None,
            duration: None,
            size: None,
            poster_path: None,
            still_path: None,
            storage_type: None,
            library_path: None,
            webdav_username: None,
            webdav_password: None,
        }
    }

    #[test]
    fn paging_uses_negative_offset_convention() {
        // gpui：offset ∈ [-max, 0]，往右翻是更负。
        assert_eq!(page_target(0.0, 800.0, 2000.0, 1.0), -800.0);
        assert_eq!(page_target(-800.0, 800.0, 2000.0, 1.0), -1600.0);
        // 末页钳住，不会超出内容。
        assert_eq!(page_target(-1600.0, 800.0, 2000.0, 1.0), -2000.0);
        // 往左翻回上一页，首页钳在 0。
        assert_eq!(page_target(-2000.0, 800.0, 2000.0, -1.0), -1200.0);
        assert_eq!(page_target(0.0, 800.0, 2000.0, -1.0), 0.0);
        // 内容不足一屏：max=0，任何方向都不动。
        assert_eq!(page_target(0.0, 800.0, 0.0, 1.0), 0.0);
    }

    #[test]
    fn seasons_come_before_specials() {
        let episodes = vec![
            row(Some(1), 1),
            row(Some(1), 2),
            row(Some(2), 1),
            row(Some(0), 1),
        ];
        let tabs = season_tabs(&episodes);
        let labels: Vec<&str> = tabs.iter().map(|tab| tab.label.as_str()).collect();
        assert_eq!(labels, vec!["第 1 季", "第 2 季", "特别篇"]);
    }

    #[test]
    fn single_season_yields_one_tab() {
        let tabs = season_tabs(&[row(Some(1), 1), row(Some(1), 2)]);
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].label, "第 1 季");
    }

    /// 综艺的分集没有季号，统一归到「特别篇」那一格。
    #[test]
    fn missing_season_falls_into_specials() {
        let tabs = season_tabs(&[row(None, 1), row(None, 2)]);
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].season(), Some(0));
        assert_eq!(tabs[0].label, "特别篇");
    }

    fn subwork(
        id: i64,
        title: &str,
        media_type: MediaType,
        tmdb_kind: Option<&str>,
        animation: Option<bool>,
    ) -> media::SubWorkRow {
        media::SubWorkRow {
            id,
            title: title.to_owned(),
            media_type,
            tmdb_kind: tmdb_kind.map(str::to_owned),
            animation,
            ..Default::default()
        }
    }

    /// 多部剧场版聚成一个「剧场版」tab；真人版、剧集型子作品各自归类。
    #[test]
    fn subwork_categories_group_by_kind() {
        let subworks = vec![
            subwork(1, "排球少年！！结束与开始", MediaType::Movie, Some("movie"), Some(true)),
            subwork(2, "排球少年！！垃圾场决战", MediaType::Movie, Some("movie"), Some(true)),
            subwork(3, "银魂", MediaType::Movie, Some("movie"), Some(false)),
            subwork(4, "银魂-三叶篇", MediaType::Anime, Some("tv"), Some(false)),
        ];
        assert_eq!(subwork_category(&subworks[0]), "剧场版");
        assert_eq!(subwork_category(&subworks[2]), "真人版");
        assert_eq!(subwork_category(&subworks[3]), "番外");
        assert_eq!(
            subwork_categories(&subworks),
            vec!["剧场版", "真人版", "番外"]
        );

        let tabs = build_tabs(&[1, 2, 0], &subworks);
        let labels: Vec<&str> = tabs.iter().map(|tab| tab.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["第 1 季", "第 2 季", "剧场版", "真人版", "番外", "特别篇"]
        );
        assert_eq!(tabs[2].target, TabTarget::Subworks("剧场版"));
    }

    /// 旧数据 animation 为 NULL：电影默认剧场版，TMDB 剧集型仍归番外。
    #[test]
    fn subwork_category_handles_missing_animation_flag() {
        let movie = subwork(1, "旧剧场版", MediaType::Movie, Some("movie"), None);
        let tv = subwork(2, "旧特别篇", MediaType::Anime, Some("tv"), None);
        assert_eq!(subwork_category(&movie), "剧场版");
        assert_eq!(subwork_category(&tv), "番外");
    }
}
