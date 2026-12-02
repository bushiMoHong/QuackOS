TARGET = clear
ARCH ?= arm

ifeq ($(ARCH),arm)
  TARGET_JSON = aarch64-unknown-quackos.json
  TARGET_DIR  = aarch64-unknown-quackos
  STRIP       = aarch64-linux-gnu-strip
else ifeq ($(ARCH),rv)
  TARGET_JSON = riscv64gc-unknown-quackos.json
  TARGET_DIR  = riscv64gc-unknown-quackos
  STRIP       = riscv64-linux-gnu-strip
else
  $(error Unknown ARCH=$(ARCH): use arm or rv)
endif

all: $(TARGET)

$(TARGET): src/main.rs Cargo.toml $(TARGET_JSON)
	RUSTFLAGS="-Zunstable-options" cargo build -Z build-std=core,compiler_builtins --target $(TARGET_JSON) --release
	cp target/$(TARGET_DIR)/release/$(TARGET) $(TARGET)
	$(STRIP) $(TARGET)

clean:
	cargo clean
	rm -f $(TARGET)
