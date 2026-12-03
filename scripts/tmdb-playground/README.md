# TMDB Playground

本地测试页，用来直接看 TMDB v3 API 返回什么，不用改 Rust 代码。

```bash
node scripts/tmdb-playground/server.mjs          # http://127.0.0.1:5178
node scripts/tmdb-playground/server.mjs --port 5200
```

启动时会自动从 `%APPDATA%\mona\mona.db` 的 `settings` 表读取
`tmdb_token` / `tmdb_proxy` / `tmdb_language` 填进页面。读不到就在页面里手填。

## 为什么要服务端转发

`api.themoviedb.org` 和 `image.tmdb.org` 在部分网络下直连会超时。页面本身只请求
`127.0.0.1`，所有 TMDB 请求（含图片）由 Node 进程发起，代理地址由请求头
`x-tmdb-proxy` 传入，所以改代理不用重启。

## 页面能做什么

- 搜索：`multi` / `movie` / `tv` / `person`，带海报、年份、评分
- 详情：电影 / 剧集，含演职员、图库、分集表、预算票房、外链
- 分集：按季切换，显示每集标题、播出日期、时长、简介
- 原始 JSON：每次请求的完整响应 + 实际 URL + 耗时 + HTTP 状态，可以复制字段路径
- 自定义端点：预置 20 多个常用端点，也能手填 path 和 query

## 实测要点

接口和 mona 里 `src/scrape/tmdb.rs` 用法一致（v4 Bearer Token）。

| 需求 | 端点 |
| --- | --- |
| 搜索 | `GET /search/{multi,movie,tv,person}?query=&year=&first_air_date_year=` |
| 详情 | `GET /{movie,tv}/{id}?append_to_response=credits,videos,images,keywords,external_ids` |
| 分集 | `GET /tv/{id}/season/{n}` |
| 图片 | `https://image.tmdb.org/t/p/{size}{path}` |

两个容易踩的坑：

1. **`images` 默认按 `language` 过滤**。中文条目 `append_to_response=images` 常常
   只有十几张海报、背景图 0 张。加上 `include_image_language=zh,en,null` 后，奥本海默
   从 13 张海报涨到 110 张、背景 0 → 126 张。mona 现在没带这个参数。
2. **图片 CDN 并发敏感**。一次渲染 20 张头像会掉 2～3 张（服务端重试后基本恢复）。
   批量下载海报时按 `src/scrape/tmdb.rs` 里那样退避重试是对的。

其他：`vote_average` 用 0 表示"暂无评分"，不是真评分；老剧的
`episode_run_time` 可能是空数组，`runtime` 为 null。

## 图片尺寸

`w45 w92 w154 w185 w300 w342 w500 w780 w1280 original`

海报列表用 `w185`／`w342`，详情页 `w500`，背景 `w780`～`w1280`。
