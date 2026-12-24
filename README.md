# lua-reqwest

基于 `reqwest` 和 `mlua` 的 Lua HTTP 客户端模块，支持 JSON、表单、原始字节、multipart，可通过 `post`/`get` 实现文件上传下载。

## 通过 LuaRocks 安装

需要先安装 [luarocks-build-rust-mlua](https://github.com/mlua-rs/luarocks-build-rust-mlua)，rockspec 会自动根据当前 Lua 版本启用 `lua51` ~ `lua55` 或 `luajit` 特性。

```sh
# 从 LuaRocks 安装
luarocks install lua-reqwest

# 本地开发安装
luarocks make lua-reqwest-0.1.0-1.rockspec
```

## 手动构建与加载

```sh
cargo build --release
# macOS / Linux 生成的动态库需要命名为 lua_reqwest.so 放在 package.cpath 中
ln -s target/release/liblua_reqwest.dylib /path/to/lua_reqwest.so   # macOS
ln -s target/release/liblua_reqwest.so /path/to/lua_reqwest.so      # Linux
```

```lua
local reqwest = require("lua_reqwest")
```

## API

- `reqwest.request(method, url, opts?)`
- `reqwest.get(url, opts?)`
- `reqwest.post(url, opts?)`
- `reqwest.put(url, opts?)`
- `reqwest.delete(url, opts?)`
- `reqwest.patch(url, opts?)`
- `reqwest.head(url, opts?)`

`opts` 字段：

- `headers`：请求头表
- `query`：URL 查询参数表
- `timeout`：超时时间（秒）
- `body`：原始字符串/字节
- `json`：Lua 值，自动转为 JSON 发送
- `form`：表单键值对
- `multipart`：multipart 分片数组，每项支持
  `{ name = "...", value = "..." }`、`{ name = "...", json = {...} }`
  或 `{ name = "...", file = "/path", filename = "...", content_type = "..." }`

返回表包含 `status`、`ok`、`url`、`headers`、`body`；当响应为 JSON 且解析成功时还包含 `json`。

## 示例

```lua
local reqwest = require("lua_reqwest")

local res = reqwest.get("https://example.com/api", {
    query = { page = 1 },
    headers = { ["X-Token"] = "secret" },
})
print(res.status, res.json)

reqwest.post("https://example.com/api", {
    json = { name = "alice", tags = { "a", "b" } },
})

reqwest.post("https://example.com/form", {
    form = { user = "bob", pass = "123" },
})

reqwest.post("https://example.com/multipart", {
    multipart = {
        { name = "title", value = "hello" },
        { name = "file", file = "/tmp/a.txt", content_type = "text/plain" },
    },
})

-- 文件下载：用 get 获取 body 后按二进制写入
local res = reqwest.get("https://example.com/file.bin")
local file = assert(io.open("/tmp/file.bin", "wb"))
file:write(res.body)
file:close()
```
