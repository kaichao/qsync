IMAGE ?= kaichao/qsync:latest
CARGO_MIRROR ?= sparse+https://rsproxy.cn/index/

.PHONY: build push

build:
	docker build --build-arg CARGO_MIRROR=$(CARGO_MIRROR) -t $(IMAGE) .

push: build
	docker push $(IMAGE)
