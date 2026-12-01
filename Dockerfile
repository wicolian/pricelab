# web: react + vite, built to static files
FROM node:26-trixie-slim AS web
WORKDIR /web
RUN npm install -g pnpm@12.3.4
COPY web/package.json web/pnpm-lock.yaml ./
RUN pnpm install --frozen-lockfile
COPY web/ ./
RUN pnpm build

# server: one rust binary that serves the api and the web build
FROM rust:1.100-slim-trixie AS server
WORKDIR /server
COPY server/Cargo.toml server/Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked && rm -rf src
COPY server/src ./src
RUN touch src/main.rs && cargo build --release --locked

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
  && useradd --system --uid 10001 pricelab && mkdir /data && chown pricelab /data
WORKDIR /app
COPY --from=server /server/target/release/pricelab /app/pricelab
COPY --from=web /web/dist /app/web
ENV PRICELAB_WEB_DIR=/app/web PRICELAB_DB=/data/pricelab.db HOST=0.0.0.0 PORT=8080
USER pricelab
VOLUME /data
EXPOSE 8080
ENTRYPOINT ["/app/pricelab"]
CMD ["serve"]
