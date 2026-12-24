rockspec_format = "3.0"
package = "lua-reqwest"
version = "0.1.0-1"

source = {
    url = "git+https://github.com/chenhuaiyuan/lua-reqwest.git",
    tag = "0.1.0",
}

description = {
    summary = "Lua HTTP client based on reqwest and mlua",
    detailed = [[
        A Lua HTTP client built with reqwest and mlua.
        Supports JSON, form, bytes, multipart, query, headers, file upload and download.
    ]],
    homepage = "https://github.com/chenhuaiyuan/lua-reqwest",
    license = "MIT",
}

build_dependencies = {
    "luarocks-build-rust-mlua >= 0.2.7-1",
}

dependencies = {
    "lua >= 5.1",
}

build = {
    type = "rust-mlua",
    default_features = false,
    modules = {
        "lua_reqwest",
    },
}
