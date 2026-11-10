## Build from the repo root:
## docker build -f example/update_logger/Dockerfile -t update_logger .
FROM rust:1.99.1-trixie AS builder
WORKDIR /builder

COPY . .

# Not a member of the repo's workspace: built on its own, starting
# from the repo's lockfile for the shared dependency versions.
RUN cp Cargo.lock example/update_logger/ && \
  cargo build --manifest-path example/update_logger/Cargo.toml --release

FROM gcr.io/distroless/cc-debian13

COPY --from=builder /builder/example/update_logger/target/release/update_logger /

EXPOSE 7000

CMD ["./update_logger"]
