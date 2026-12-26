# The server only. The app runs on people's own computers.
FROM rust:1-slim-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN cargo build --release --locked --no-default-features --features server

FROM debian:trixie-slim
COPY --from=build /src/target/release/voicespeak-server /usr/local/bin/
RUN mkdir /data && chown 1000:1000 /data
USER 1000:1000
ENV ADDR=0.0.0.0:3000 DATA=/data
VOLUME /data
EXPOSE 3000
CMD ["voicespeak-server"]
