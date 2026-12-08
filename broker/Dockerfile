# Build from the repository root (the broker shares the workspace):
#   docker build -f broker/Dockerfile .
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p discostu-broker --bins

FROM debian:bookworm-slim
COPY --from=build /src/target/release/discostu-broker /usr/local/bin/discostu-broker
# ONE-TIME: copies groups.json into broker.db on first start, then does
# nothing. Remove with broker/src/bin/migrate-json.rs once it has run.
COPY --from=build /src/target/release/migrate-json /usr/local/bin/migrate-json
ENV BROKER_DATA=/data
EXPOSE 47900/udp
CMD ["sh", "-c", "migrate-json; exec discostu-broker"]
