#pragma once
#include <cstdint>
#include <limits>
#include <cstddef>
#include <type_traits>

// Renderer-requested nominal storage only. Opaque driver padding,
// decoder surfaces, registered backing and swapchains are not inferable.
namespace video_memory {
// Exact sibling of Rust repr(C) video_memory::{Pool,FrameMemory,CoreMemory}.
// Only fixed-width numeric values, no pointers, media metadata or identity.
struct Pool {
    uint64_t shape_known, width, height, initial_count_known, initial_count;
};
struct FrameMemory {
    uint64_t known, width, height, backend, format_known, format, component_depth;
    uint64_t pitch0, pitch1, pitch2, pitch3;
    Pool output_pool;
    uint64_t pool_relation;
};
struct CoreMemory {
    uint64_t actor_snapshot_known, decoder_present, coded_known, coded_width, coded_height;
    Pool codec_pool;
    FrameMemory last_frame;
    uint64_t actor_next_count, actor_compressed_count, actor_compressed_bytes;
    uint64_t presentation_queue_known, presentation_queue_count, presentation_queue_limit;
};
static_assert(std::is_standard_layout_v<Pool> && std::is_trivially_copyable_v<Pool>);
static_assert(std::is_standard_layout_v<FrameMemory> && std::is_trivially_copyable_v<FrameMemory>);
static_assert(std::is_standard_layout_v<CoreMemory> && std::is_trivially_copyable_v<CoreMemory>);
static_assert(sizeof(Pool)==5*sizeof(uint64_t) && alignof(Pool)==alignof(uint64_t));
static_assert(sizeof(FrameMemory)==17*sizeof(uint64_t) && alignof(FrameMemory)==alignof(uint64_t));
static_assert(offsetof(FrameMemory,output_pool)==11*sizeof(uint64_t));
static_assert(offsetof(FrameMemory,pool_relation)==16*sizeof(uint64_t));
static_assert(sizeof(CoreMemory)==33*sizeof(uint64_t) && sizeof(CoreMemory)==264);
static_assert(alignof(CoreMemory)==alignof(uint64_t));
static_assert(offsetof(CoreMemory,codec_pool)==5*sizeof(uint64_t));
static_assert(offsetof(CoreMemory,last_frame)==10*sizeof(uint64_t));
static_assert(offsetof(CoreMemory,actor_next_count)==27*sizeof(uint64_t));
static_assert(offsetof(CoreMemory,presentation_queue_known)==30*sizeof(uint64_t));
static_assert(offsetof(CoreMemory,presentation_queue_limit)==32*sizeof(uint64_t));
constexpr bool dataLayoutKnown(const FrameMemory& frame){
    // An FFmpeg hardware-format code alone does not describe surface
    // samples. A component depth is available only for an actual layout.
    return frame.format_known && frame.component_depth;
}
constexpr bool pitchKnown(const FrameMemory& frame){
    return frame.pitch0 || frame.pitch1 || frame.pitch2 || frame.pitch3;
}
static_assert(!dataLayoutKnown(FrameMemory{}));
static_assert(!dataLayoutKnown(FrameMemory{1,1920,1080,2,1,117,0,0,0,0,0,{},0}));
static_assert(dataLayoutKnown(FrameMemory{1,1920,1080,2,1,159,10,0,0,0,0,{},0}));
static_assert(!pitchKnown(FrameMemory{}));

constexpr uint64_t mul(uint64_t a,uint64_t b){
    return b&&a>std::numeric_limits<uint64_t>::max()/b
        ?std::numeric_limits<uint64_t>::max():a*b;
}
constexpr uint64_t add(uint64_t a,uint64_t b){
    return a>std::numeric_limits<uint64_t>::max()-b
        ?std::numeric_limits<uint64_t>::max():a+b;
}
constexpr uint64_t image(uint64_t width,uint64_t height,uint64_t bytesPerTexel,uint64_t samples=1){
    return mul(mul(mul(width,height),bytesPerTexel),samples);
}
constexpr uint64_t planes(uint64_t width,uint64_t height,unsigned layout,bool tenBit,bool imported){
    if(imported||!width||!height||layout>2)return 0;
    if(!layout)return image(width,height,4);
    const uint64_t bytes=tenBit?2:1;
    const uint64_t cw=width/2+width%2,ch=height/2+height%2;
    return add(image(width,height,bytes),image(cw,ch,2*bytes));
}
static_assert(planes(1920,1080,1,false,false)==3110400);
static_assert(planes(1920,1080,1,true,false)==6220800);
static_assert(planes(3840,2160,2,true,false)==24883200);
static_assert(planes(3,3,1,false,false)==17);
static_assert(planes(3,3,2,true,false)==34);
static_assert(planes(1920,1080,1,true,true)==0);
static_assert(image(3840,2160,4)==33177600);
static_assert(image(std::numeric_limits<uint64_t>::max(),2,4)==std::numeric_limits<uint64_t>::max());
}
