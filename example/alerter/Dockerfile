## Build from the repo root:
## docker build -f example/alerter/Dockerfile -t alerter .
FROM rust:1.98.0-trixie AS builder
WORKDIR /builder

COPY . .

# Not a member of the repo's workspace: built on its own, starting
# from the repo's lockfile for the shared dependency versions.
RUN cp Cargo.lock example/alerter/ && \
  cargo build --manifest-path example/alerter/Cargo.toml --release

FROM gcr.io/distroless/cc-debian13

COPY --from=builder /builder/example/alerter/target/release/alerter /

EXPOSE 7000

CMD ["./alerter"]
