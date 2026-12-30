# The relay for apps that dial in to Airlock (docs/Airlock.md)
FROM rust:1.92-alpine AS build
RUN apk add --no-cache musl-dev gcc cmake make perl
WORKDIR /src
COPY . .
ARG EXAMPLE=
# Separately, so that the relay doesn't get the features that only the example needs. Without the build files, as those
# take gigabytes.
RUN mkdir /out \
    && cargo build --locked --release -p airlock-relay \
    && cp target/release/airlock-relay /out \
    && if [ -n "$EXAMPLE" ]; then \
        cargo build --locked --release -p airlock-tunnel --example hello && cp target/release/examples/hello /out; \
    fi \
    && rm -rf target /usr/local/cargo/registry

# for CI only: an app that dials in
FROM scratch AS example
COPY --from=build /out/hello /hello
USER 65532:65532
ENTRYPOINT ["/hello"]

FROM scratch
COPY --from=build /out/airlock-relay /airlock-relay
USER 65532:65532
ENTRYPOINT ["/airlock-relay"]
