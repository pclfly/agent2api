# 用本地 musl 产物构建 Docker 镜像（不依赖 registry）
#
# 在路由器上执行（需要已安装 /usr/sbin/agent2api-server 与 ui/）：
#   sh build-docker-local.sh [tag]
#
# 为什么是 scratch：
#   - 二进制是 aarch64-unknown-linux-musl 全静态（无 PT_INTERP），不挑 base；
#   - 路由器访问不了 Docker Hub（registry-1.docker.io 超时），scratch 不需要 pull；
#   - 省掉 Debian/Alpine 的几十 MB。
#
# 为什么要拷 busybox + musl：
#   - 程序清残留 mihomo 时会 `Command::new("kill")`，scratch 里没有 kill；
#   - OpenWrt 的 /bin/busybox 是动态链接 musl，所以要连 libc 一起拷。
#
# 注意：本镜像的 AGENT2API_SELF_UPDATE=0。容器内自更新下载的是 glibc 包，
# 换掉 musl 二进制后会起不来；升级请重建镜像并换容器。

set -e

TAG="${1:-agent2api:local}"
CTX=/tmp/agent2api-image

[ -f /usr/sbin/agent2api-server ] || {
	echo "未找到 /usr/sbin/agent2api-server：先完成原生安装" >&2
	exit 1
}
[ -d /usr/share/agent2api/ui ] || {
	echo "未找到 /usr/share/agent2api/ui" >&2
	exit 1
}
[ -f /etc/ssl/certs/ca-certificates.crt ] || {
	echo "缺少 CA 证书：apk add ca-bundle / opkg install ca-bundle" >&2
	exit 1
}

rm -rf "$CTX"
mkdir -p "$CTX"

cp /usr/sbin/agent2api-server "$CTX/"
cp -r /usr/share/agent2api/ui "$CTX/ui"
cp /etc/ssl/certs/ca-certificates.crt "$CTX/"
cp /lib/libc.so "$CTX/libc.so"
cp /lib/libc.so "$CTX/ld-musl-aarch64.so.1"
cp /bin/busybox "$CTX/busybox"
cp /bin/busybox "$CTX/kill"
cp /bin/busybox "$CTX/sh"

cat > "$CTX/Dockerfile" <<'EOF'
FROM scratch

# musl 运行库：只为了 /bin/busybox（kill / sh）
COPY libc.so /lib/libc.so
COPY ld-musl-aarch64.so.1 /lib/ld-musl-aarch64.so.1

# busybox 按 argv[0] 分派 applet，复制成 kill / sh 即可
COPY busybox /bin/busybox
COPY kill /bin/kill
COPY sh /bin/sh

# mihomo 拉 http proxy-provider 时需要系统 CA（Rust 侧用 webpki-roots）
COPY ca-certificates.crt /etc/ssl/certs/ca-certificates.crt

COPY agent2api-server /usr/local/bin/agent2api-server
COPY ui /app/ui

ENV PATH=/usr/local/bin:/usr/bin:/bin:/sbin:/usr/sbin \
    AGENT2API_HOST=0.0.0.0 \
    AGENT2API_PROXY_HOME=/data \
    AGENT2API_UI_DIR=/app/ui \
    AGENT2API_SELF_UPDATE=0 \
    TZ=CST-8

VOLUME ["/data"]
EXPOSE 3065
ENTRYPOINT ["/usr/local/bin/agent2api-server"]
EOF

docker build -t "$TAG" "$CTX"
docker images "$TAG"

cat <<EOF

已构建：$TAG

切换前先停原生服务，再起容器（两者不要同时跑同一个数据目录）：
  /etc/init.d/agent2api stop
  docker rm -f agent2api 2>/dev/null
  docker run -d --name agent2api \\
    --restart unless-stopped \\
    --network host \\
    --read-only \\
    --tmpfs /tmp:size=64m \\
    --cap-drop ALL \\
    --security-opt no-new-privileges \\
    -v /mnt/agent2api:/data \\
    $TAG

  docker logs -f agent2api
  curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:3065/health

回滚：
  docker rm -f agent2api
  /etc/init.d/agent2api start
EOF
