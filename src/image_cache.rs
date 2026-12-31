//! 按解码后字节数设上限的全局 LRU 图片缓存。
//!
//! 背景：GPUI 的 `img()` 在不显式传入 `.image_cache(...)` 时会落入 App 级全局
//! `loading_assets` 缓存（`window.use_asset`）。该缓存没有容量上限、从不自动淘汰，
//! 只有手动调用 `remove_asset` 才会移除；且图片绘制时会被上传到各窗口的纹理图集
//! （sprite atlas），只有调用 `drop_image` 才会从图集移除。
//!
//! 结果：浏览过的每张海报、背景图、剧照、头像都会以未压缩 BGRA（宽×高×4 字节）永久驻留，
//! 内存随浏览量只增不减。
//!
//! 本模块实现 `ImageCache` 并挂到应用根节点，所有页面共享同一实例：
//! - 按解码像素总字节数限容（默认 160 MiB），超出时按 LRU 淘汰；
//! - 淘汰时释放条目引用（未完成的加载任务随之取消），并调用 `drop_image` 移除纹理；
//! - 删除纹理延迟到当前帧 `present()` 之后执行，随后 `refresh_windows()` 强制下一帧
//!   跳过视图缓存（`reuse_paint`）全量重绘，避免回放引用旧图集槽位的图元。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use gpui_kit::{
    App, AppContext, Entity, ImageCache, ImageCacheError, ImageCacheItem, RenderImage, Resource,
    Window, hash,
};

/// 默认解码图片缓存上限：160 MiB。
///
/// 约可容纳 ~175 张 400×600 海报缩略图（0.92 MiB/张），即近 3 页海报墙（每页 56 张）；
/// 配合 1280×720 背景图（3.5 MiB/张）共享预算，既能秒开回翻页面，又有明确的内存天花板。
pub const DEFAULT_MAX_IMAGE_BYTES: usize = 160 * 1024 * 1024;

/// 纹理从图集移除前的延迟（跨多个显示帧，避开 GPU 异步 command buffer 对旧纹理区域的读取）。
const TEXTURE_RELEASE_DELAY: Duration = Duration::from_millis(64);

/// 被淘汰条目的重载冷却期。
///
/// 防止极端情况下当前页图片总量超过预算时的「淘汰 → 强制全窗重绘 → 重绘重新请求同一批图
/// → 再次超预算淘汰」死循环：冷却期内的重复请求返回 None 且不再挤占他人、不再触发重绘。
const EVICT_COOLDOWN: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
struct EntryMeta {
    /// 解码后占用的字节数；0 表示仍在加载中（暂不占用预算）。
    bytes: usize,
    last_used: u64,
}

/// 纯 Rust 的字节预算 + LRU 淘汰策略（与 GPUI 类型解耦，便于单测）。
struct LruPolicy {
    max_bytes: usize,
    used_bytes: usize,
    tick: u64,
    entries: HashMap<u64, EntryMeta>,
    cooldown: HashMap<u64, Instant>,
    cooldown_duration: Duration,
}

impl LruPolicy {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            used_bytes: 0,
            tick: 0,
            entries: HashMap::new(),
            cooldown: HashMap::new(),
            cooldown_duration: EVICT_COOLDOWN,
        }
    }

    fn in_cooldown(&self, key: u64, now: Instant) -> bool {
        self.cooldown
            .get(&key)
            .is_some_and(|&at| now.saturating_duration_since(at) < self.cooldown_duration)
    }

    fn touch(&mut self, key: u64) {
        self.tick += 1;
        let now = self.tick;
        self.entries
            .entry(key)
            .or_insert(EntryMeta {
                bytes: 0,
                last_used: now,
            })
            .last_used = now;
    }

    fn set_bytes(&mut self, key: u64, bytes: usize) {
        let Some(meta) = self.entries.get_mut(&key) else {
            return;
        };
        self.used_bytes = self.used_bytes.saturating_sub(meta.bytes).saturating_add(bytes);
        meta.bytes = bytes;
    }

    fn remove(&mut self, key: u64) {
        if let Some(meta) = self.entries.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(meta.bytes);
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.used_bytes = 0;
        self.cooldown.clear();
    }

    /// 超出预算时按 LRU 淘汰最久未使用的条目（跳过 `protected`），返回被淘汰的 key 列表。
    ///
    /// 先淘汰已加载完成（占字节）的条目以快速释放真实内存；若这样仍超预算（例如只有单张超大图），
    /// 再取消最旧的未完成任务，避免过多解码任务堆积。
    fn evict_over_budget(&mut self, protected: u64, now: Instant) -> Vec<u64> {
        self.cooldown
            .retain(|_, at| now.saturating_duration_since(*at) < self.cooldown_duration);
        if self.used_bytes <= self.max_bytes {
            return Vec::new();
        }
        let mut evicted = Vec::new();
        for want_loaded in [true, false] {
            let mut candidates: Vec<(u64, u64)> = self
                .entries
                .iter()
                .filter(|(key, meta)| **key != protected && (meta.bytes > 0) == want_loaded)
                .map(|(&key, meta)| (key, meta.last_used))
                .collect();
            candidates.sort_unstable_by_key(|&(_, last_used)| last_used);

            for (key, _) in candidates {
                if self.used_bytes <= self.max_bytes {
                    break;
                }
                self.remove(key);
                self.cooldown.insert(key, now);
                evicted.push(key);
            }
            if self.used_bytes <= self.max_bytes {
                break;
            }
        }

        evicted
    }
}

#[derive(Default)]
struct PendingBatch {
    scheduled: bool,
    images: Vec<Arc<RenderImage>>,
}

pub struct LruImageCache {
    policy: LruPolicy,
    items: HashMap<u64, ImageCacheItem>,
    pending: Rc<RefCell<PendingBatch>>,
}

impl std::fmt::Debug for LruImageCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LruImageCache")
            .field("max_bytes", &self.policy.max_bytes)
            .field("entries", &self.items.len())
            .field("used_bytes", &self.policy.used_bytes)
            .finish()
    }
}


impl LruImageCache {
    /// 创建图片缓存实体。
    ///
    /// 调用方必须长期持有返回的强引用 `Entity`（例如存到根视图结构体字段里），
    /// 并在根节点 `.image_cache(entity.clone())` 挂载。不能仅存 WeakEntity：
    /// GPUI 在 `div` 渲染阶段之外不会持有 `Entity` 强引用，弱引用会让实体在首次绘制后即被释放、
    /// 中断所有正在进行的图片解码任务。
    pub fn new(max_bytes: usize, cx: &mut App) -> Entity<Self> {
        let entity = cx.new(|_| Self {
            policy: LruPolicy::new(max_bytes),
            items: HashMap::new(),
            pending: Rc::new(RefCell::new(PendingBatch::default())),
        });
        cx.observe_release(&entity, |cache, cx| {
            cache.release_all(cx, false);
        })
        .detach();
        entity
    }

    #[allow(dead_code)]
    pub fn used_bytes(&self) -> usize {
        self.policy.used_bytes
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn drop_loaded(&mut self, keys: Vec<u64>) -> Vec<Arc<RenderImage>> {
        let mut images = Vec::new();
        for key in keys {
            self.policy.remove(key);
            if let Some(item) = self.items.remove(&key)
                && let Some(Ok(image)) = item.get()
            {
                images.push(image);
            }
        }
        images
    }

    fn schedule_drop(&self, cx: &mut App, images: Vec<Arc<RenderImage>>) {
        if images.is_empty() {
            return;
        }
        let needs_schedule = {
            let mut pending = self.pending.borrow_mut();
            pending.images.extend(images);
            if pending.scheduled {
                false
            } else {
                pending.scheduled = true;
                true
            }
        };
        if !needs_schedule {
            return;
        }

        // 时序关键（跨平台，特别是 macOS Metal 的 Shared/Managed 纹理）：
        // 1. 先通过 cx.defer 排到当前帧 window.present() 之后，避免正在提交的当前帧引用失效 tile；
        // 2. 再异步等待约 64ms（跨 3~4 个 60Hz 帧周期）：因为 window.present() 在 Metal/DirectX 下是异步
        //    commit，GPU 可能仍在读取上一帧的图集区域；立刻删除并分配复用同一区域会让 GPU 读到半新半旧的像素；
        // 3. 等到 GPU 在途命令缓冲早已执行完后，再批量 drop_image 从图集移除并 refresh_windows() 强制下一帧
        //    跳过视图缓存（reuse_prepaint / reuse_paint）全量重绘。
        //    注意：新图加载上传时，旧 tile 尚未删除，etagere 分配器只会分配别的空闲槽位，不会覆盖旧图；
        //    CPU 侧预算在 evict 时已经即时释放，纹理稍晚几十毫秒回收不影响缓存上限的及时生效。
        let batch = Rc::clone(&self.pending);
        cx.defer(move |cx| {
            let timer = cx.background_executor().timer(TEXTURE_RELEASE_DELAY);
            cx.spawn(async move |cx| {
                timer.await;
                let images = cx.update(|cx| {
                    let mut pending = batch.borrow_mut();
                    pending.scheduled = false;
                    let images = std::mem::take(&mut pending.images);
                    for image in &images {
                        cx.drop_image(image.clone(), None);
                    }
                    cx.refresh_windows();
                    images
                });
                // 在 update 返回后再释放最后一个 Arc 引用，确保 CPU 像素缓冲也随之回收。
                drop(images);
            })
            .detach();
        });
    }

    fn release_all(&mut self, cx: &mut App, defer: bool) {
        self.policy.clear();
        let images: Vec<Arc<RenderImage>> = self
            .items
            .drain()
            .filter_map(|(_, item)| item.get())
            .filter_map(Result::ok)
            .collect();
        if defer {
            self.schedule_drop(cx, images);
        } else {
            for image in images {
                cx.drop_image(image, None);
            }
        }
    }

    #[allow(dead_code)]
    pub fn clear(&mut self, cx: &mut App) {
        self.release_all(cx, true);
    }

    fn load_inner(
        &mut self,
        source: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let key = hash(source);
        let now = Instant::now();

        // 冷却期内的被淘汰条目（或刚解码失败的条目）直接返回 None：
        // 不重新拉起解码、不挤占其它条目，防止「淘汰→全窗重绘→再加载→再淘汰」循环。
        if !self.items.contains_key(&key) && self.policy.in_cooldown(key, now) {
            return None;
        }

        if !self.items.contains_key(&key) {
            self.items.insert(key, ImageCacheItem::new(source, cx));
        }
        self.policy.touch(key);

        // 同步已完成加载的字节账本（仅取一次克隆并测量尺寸，不重复解码）；
        // 失败的加载移出并进入冷却期，避免坏文件每次重绘都重试打满 CPU。
        let mut failed = Vec::new();
        let mut accounted: Vec<(u64, usize)> = Vec::new();
        for (k, item) in &self.items {
            match item.get() {
                None => accounted.push((*k, 0)),
                Some(Ok(image)) => accounted.push((*k, image_bytes(&image))),
                Some(Err(_)) => failed.push(*k),
            }
        }
        for (k, bytes) in accounted {
            self.policy.set_bytes(k, bytes);
        }
        let failed_current = failed.contains(&key);
        for k in failed {
            self.policy.remove(k);
            self.items.remove(&k);
        }
        if failed_current {
            self.policy.cooldown.insert(key, now);
            return None;
        }

        let evicted = self.policy.evict_over_budget(key, now);
        let images = self.drop_loaded(evicted);
        self.schedule_drop(cx, images);

        self.items.get(&key).and_then(|item| item.use_image(window))
    }
}

impl ImageCache for LruImageCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        self.load_inner(resource, window, cx)
    }
}

fn image_bytes(image: &RenderImage) -> usize {
    let mut total = 0usize;
    for frame in 0..image.frame_count() {
        if let Some(bytes) = image.as_bytes(frame) {
            total = total.saturating_add(bytes.len());
        } else {
            let size = image.size(frame);
            total = total.saturating_add(
                size.width.0.max(0) as usize * size.height.0.max(0) as usize * 4,
            );
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_evicts_oldest_unprotected_items() {
        let now = Instant::now();
        let mut policy = LruPolicy::new(300);
        for key in 1..=3 {
            policy.touch(key);
            policy.set_bytes(key, 100);
        }
        assert_eq!(policy.used_bytes, 300);

        // 访问 1，使 2 成为最久未使用。
        policy.touch(1);
        // 插入 4 共 400 字节，超预算 100 -> 淘汰最旧的 2（1 被保护也不会被淘汰）。
        policy.touch(4);
        policy.set_bytes(4, 100);
        let evicted = policy.evict_over_budget(4, now);
        assert_eq!(evicted, vec![2]);
        assert_eq!(policy.used_bytes, 300);
        assert_eq!(policy.entries.len(), 3);
    }

    #[test]
    fn loading_entries_do_not_consume_byte_budget_and_cancel_when_needed() {
        let now = Instant::now();
        let mut policy = LruPolicy::new(150);
        policy.touch(1);
        policy.set_bytes(1, 100);
        policy.touch(2);
        policy.set_bytes(2, 60);

        // 未完成的加载不占字节预算：当前 used = 160 超 150，先淘汰已加载的最旧项 1，
        // 剩下 60 字节 <= 150，不需要取消加载中的 3。
        policy.touch(3);
        let evicted = policy.evict_over_budget(3, now);
        assert_eq!(evicted, vec![1]);
        assert_eq!(policy.used_bytes, 60);
        assert!(policy.entries.contains_key(&3));

        // 插入超大图 4（200 字节 > 上限 150）：
        // 1) 先淘汰已加载的最旧项 2（剩 200 字节仍超预算）；
        // 2) 已无其它未受保护的已加载项，进入兜底阶段取消加载中的任务 3；
        // 3) 保护对象 4 本身保留（其加载结果返回后由后续 LRU 策略处理）。
        policy.touch(4);
        policy.set_bytes(4, 200);
        let evicted = policy.evict_over_budget(4, now);
        assert_eq!(evicted, vec![2, 3]);
        assert_eq!(policy.used_bytes, 200);
        assert!(policy.entries.contains_key(&4));
    }

    #[test]
    fn protected_entry_is_never_evicted_even_if_oversized() {
        let now = Instant::now();
        let mut policy = LruPolicy::new(100);
        policy.touch(1);
        policy.set_bytes(1, 500);
        assert!(policy.evict_over_budget(1, now).is_empty());
        assert!(policy.entries.contains_key(&1));
    }

    #[test]
    fn removing_and_clearing_updates_used_bytes() {
        let now = Instant::now();
        let mut policy = LruPolicy::new(1000);
        for key in 1..=10 {
            policy.touch(key);
            policy.set_bytes(key, 50);
        }
        assert_eq!(policy.used_bytes, 500);
        policy.remove(3);
        policy.remove(3); // 重复删除幂等
        assert_eq!(policy.used_bytes, 450);
        policy.clear();
        assert_eq!(policy.used_bytes, 0);
        assert!(policy.entries.is_empty());
        let _ = now;
    }

    #[test]
    fn evicts_by_lru_among_many_items() {
        let now = Instant::now();
        let mut policy = LruPolicy::new(250);
        for key in 1..=3 {
            policy.touch(key);
            policy.set_bytes(key, 100);
        }
        assert_eq!(policy.used_bytes, 300);
        assert_eq!(policy.evict_over_budget(99, now), vec![1]);
        assert_eq!(policy.used_bytes, 200);
        policy.touch(2); // 把 2 刷新为最新，剩下 3 是最旧
        policy.touch(4);
        policy.set_bytes(4, 100);
        assert_eq!(policy.evict_over_budget(4, now), vec![3]);
        assert_eq!(policy.used_bytes, 200);
    }

    #[test]
    fn cooldown_blocks_immediate_reload_and_expires() {
        let start = Instant::now();
        let mut policy = LruPolicy::new(100);
        policy.cooldown_duration = Duration::from_secs(2);
        policy.touch(1);
        policy.set_bytes(1, 100);
        policy.touch(2);
        policy.set_bytes(2, 100);
        assert_eq!(policy.evict_over_budget(2, start), vec![1]);
        assert!(policy.in_cooldown(1, start));
        assert!(policy.in_cooldown(1, start + Duration::from_millis(500)));
        assert!(!policy.in_cooldown(1, start + Duration::from_secs(3)));
    }
}
