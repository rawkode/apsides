# Prepared immutable base; building this fixture requires no package installation.
FROM bash:5.2.37@sha256:3bee76a96d86d5d2d5efc7c1c570e5a7c95db22348a26944e0e546fa174e3324
COPY --chmod=0555 run.sh respond.sh /fixture/
USER 65532:65532
ENTRYPOINT ["bash", "/fixture/run.sh"]
