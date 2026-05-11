FROM rust:1.93.0 AS chef
RUN rust_target=$(rustc -vV | awk '/^host:/{ print $2 }') && \
  curl https://github.com/cargo-bins/cargo-binstall/releases/latest/download/cargo-binstall-$rust_target.tgz -fL | tar xz -C $CARGO_HOME/bin
RUN cargo binstall -y cargo-chef@0.1.70
WORKDIR /usr/src/app

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /usr/src/app/recipe.json .
ENV CARGO_INCREMENTAL=0
RUN cargo chef cook -p graph-bench-xsys --release
COPY . .
RUN cargo build -p graph-bench-xsys --release --locked

FROM debian:bookworm-slim AS runtime
RUN apt-get update && \
    apt-get install -y ca-certificates libssl-dev curl && \
    rm -rf /var/lib/apt/lists/*
COPY --from=builder /usr/src/app/target/release/graph-bench-xsys /usr/local/bin/
COPY modules/graph-bench-xsys/graph_module.wasm /app/graph_module.wasm

ENV RUST_BACKTRACE=1
ENTRYPOINT ["graph-bench-xsys"]
CMD ["--output-json", "/results/bench-results.json"]
