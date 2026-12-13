#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <etherfabric/base.h>
#include <etherfabric/memreg.h>
#include <etherfabric/pd.h>
#include <etherfabric/vi.h>

#define KB_EFVI_BUF_STRIDE 2048U

struct kb_efvi_rx_slot {
   const uint8_t *data;
   uint32_t len;
   uint32_t pkt_id;
   uint64_t hw_ts_ns;
};

struct kb_efvi_ctx {
   ef_driver_handle dh;
   ef_pd pd;
   ef_vi vi;
   ef_memreg memreg;
   uint8_t *dma_base;
   size_t dma_bytes;
   uint32_t ring_capacity;
   uint32_t rx_prefix_len;
   uint8_t has_hw_ts;
};

struct kb_efvi_ctx *kb_efvi_open(
   const char *iface_name,
   uint32_t ring_capacity,
   uint8_t enable_hw_ts,
   int *out_err) {
   if (iface_name == NULL || ring_capacity == 0 || (ring_capacity & (ring_capacity - 1)) != 0) {
       if (out_err) *out_err = -22;
       return NULL;
   }

  struct kb_efvi_ctx *ctx = (struct kb_efvi_ctx *)calloc(1, sizeof(*ctx));
  if (ctx == NULL) {
      if (out_err) *out_err = -12;
      return NULL;
  }

  int rc = ef_driver_open(&ctx->dh);
  if (rc < 0) {
      if (out_err) *out_err = rc;
      free(ctx);
      return NULL;
  }

  rc = ef_pd_alloc_by_name(&ctx->pd, ctx->dh, iface_name, EF_PD_DEFAULT);
  if (rc < 0) {
      if (out_err) *out_err = rc;
      ef_driver_close(ctx->dh);
      free(ctx);
      return NULL;
  }

   enum ef_vi_flags flags = enable_hw_ts ? EF_VI_RX_TIMESTAMPS :
EF_VI_FLAGS_DEFAULT;
   rc = ef_vi_alloc_from_pd(&ctx->vi, ctx->dh, &ctx->pd, ctx->dh, -1, (int)ring_capacity, 0, NULL,
-1, flags);
   if (rc < 0) {
       if (out_err) *out_err = rc;
       ef_pd_free(&ctx->pd, ctx->dh);
       ef_driver_close(ctx->dh);
       free(ctx);
       return NULL;
   }

  ctx->ring_capacity = ring_capacity;
  ctx->rx_prefix_len = (uint32_t)ef_vi_receive_prefix_len(&ctx->vi);
  ctx->has_hw_ts = enable_hw_ts ? 1 : 0;
  ctx->dma_bytes = (size_t)ring_capacity * KB_EFVI_BUF_STRIDE;

  void *mem = mmap(
      NULL,
      ctx->dma_bytes,
      PROT_READ | PROT_WRITE,
      MAP_PRIVATE | MAP_ANONYMOUS | MAP_HUGETLB,
      -1,
      0);
  if (mem == MAP_FAILED) {
      mem = mmap(
         NULL,
         ctx->dma_bytes,
         PROT_READ | PROT_WRITE,
         MAP_PRIVATE | MAP_ANONYMOUS,
         -1,
         0);
    }
    if (mem == MAP_FAILED) {
        if (out_err) *out_err = -12;
        ef_vi_free(&ctx->vi, ctx->dh);
        ef_pd_free(&ctx->pd, ctx->dh);
        ef_driver_close(ctx->dh);
        free(ctx);
        return NULL;
    }

    memset(mem, 0, ctx->dma_bytes);
    ctx->dma_base = (uint8_t *)mem;

  rc = ef_memreg_alloc(&ctx->memreg, ctx->dh, &ctx->pd, ctx->dh, ctx->dma_base, ctx-
>dma_bytes);
  if (rc < 0) {
      if (out_err) *out_err = rc;
      munmap(ctx->dma_base, ctx->dma_bytes);
      ef_vi_free(&ctx->vi, ctx->dh);
      ef_pd_free(&ctx->pd, ctx->dh);
      ef_driver_close(ctx->dh);
      free(ctx);
      return NULL;
  }

  // Pre-post all RX DMA descriptors during Init.
  for (uint32_t i = 0; i < ring_capacity; ++i) {
     ef_addr dma_addr = ef_memreg_dma_addr(&ctx->memreg, (size_t)i *
KB_EFVI_BUF_STRIDE);
     ef_vi_receive_init(&ctx->vi, dma_addr, (ef_request_id)i);
  }
  ef_vi_receive_push(&ctx->vi);

    if (out_err) *out_err = 0;
    return ctx;
}

uint32_t kb_efvi_poll_rx_burst(
   struct kb_efvi_ctx *ctx,
   struct kb_efvi_rx_slot *out_slots,
   uint32_t max_slots) {
   ef_event evs[64];
   const uint32_t req = max_slots < 64 ? max_slots : 64;
    const int n_ev = ef_eventq_poll(&ctx->vi, evs, (int)req);
    uint32_t rx_count = 0;

    for (int i = 0; i < n_ev; ++i) {
       if (EF_EVENT_TYPE(evs[i]) == EF_EVENT_TYPE_RX) {
           const uint32_t id = (uint32_t)EF_EVENT_RX_RQ_ID(evs[i]);
           const uint32_t bytes = (uint32_t)EF_EVENT_RX_BYTES(evs[i]);
           uint8_t *slot_base = ctx->dma_base + ((size_t)id * KB_EFVI_BUF_STRIDE);

            uint64_t ts_ns = 0;
            if (ctx->has_hw_ts) {
                struct timespec ts;
                unsigned ts_flags = 0;
                if (ef_vi_receive_get_timestamp_with_sync_flags(
                       &ctx->vi, slot_base, &ts, &ts_flags) == 0) {
                    ts_ns = (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
                }
            }

            const uint32_t frame_len =
               bytes > ctx->rx_prefix_len ? (bytes - ctx->rx_prefix_len) : 0U;
            out_slots[rx_count].data = slot_base + ctx->rx_prefix_len;
            out_slots[rx_count].len = frame_len;
            out_slots[rx_count].pkt_id = id;
            out_slots[rx_count].hw_ts_ns = ts_ns;
            rx_count += 1;
        }
    }

    return rx_count;
}

void kb_efvi_repost_rx_bulk(
  struct kb_efvi_ctx *ctx,
  const struct kb_efvi_rx_slot *slots,
  uint32_t count) {
  if (count == 0) {
      return;
  }
  for (uint32_t i = 0; i < count; ++i) {
      const uint32_t id = slots[i].pkt_id;
      ef_addr dma_addr = ef_memreg_dma_addr(&ctx->memreg, (size_t)id *
KB_EFVI_BUF_STRIDE);
      ef_vi_receive_init(&ctx->vi, dma_addr, (ef_request_id)id);
    }
    ef_vi_receive_push(&ctx->vi);
}

int kb_efvi_transmit(
  struct kb_efvi_ctx *ctx,
  ef_addr dma_addr,
  uint16_t len,
  uint32_t request_id) {
  if (ctx == NULL || len == 0) return -22;
  return ef_vi_transmit(&ctx->vi, dma_addr, len, (ef_request_id)request_id);
}

void kb_efvi_close(struct kb_efvi_ctx *ctx) {
  if (ctx == NULL) {
      return;
  }
  ef_memreg_free(&ctx->memreg, ctx->dh);
  munmap(ctx->dma_base, ctx->dma_bytes);
  ef_vi_free(&ctx->vi, ctx->dh);
  ef_pd_free(&ctx->pd, ctx->dh);
  ef_driver_close(ctx->dh);
  free(ctx);
}
