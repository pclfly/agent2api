# 独立只读请求面板

Node 18.2+，无依赖。零宿主改动：不改官方 UI、不注册插件页面，只调用受保护的
`GET /api/stats/requests`。适合承载本地定制里“请求大表/额外筛选”那部分需求。

```powershell
cd extensions/panel
node --test test/panel.test.mjs
# 用任意静态服务器打开 index.html，例如：
python -m http.server 18080
```

**取数边界**：查询参数走白名单（`from/to/provider/status/limit/offset/completedOnly/view`），
`limit` 上限 200；只允许 `https`，本机回环可用 `http`；地址不得内嵌凭据、查询串或
片段。令牌只放 `Authorization: Bearer`，不落 URL、不进错误文本；只存本标签页的
`sessionStorage`。

**展示边界**：行只投影允许字段（`rowId/id/ts/model/provider/status/durationMs/
firstResponseMs/token 三项/credit/creditSource/costUsd/isTest`），原响应里的
`raw`、headers、错误正文一律丢弃；控制字符清除、字符串截断 120 字符。
`credit` 后附 `creditSource`，不把无来源读数当积分合计。

**失败行为**：非 2xx 只报状态码，不读正文；跨源跳转、非 JSON、非 `success:true`
信封都拒绝；分页信息由 `matched` 计算，不用全库 `total`。
