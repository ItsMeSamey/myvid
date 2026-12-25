#pragma once
#include <cstdint>
#include <limits>

// Renderer-requested nominal storage only. Opaque driver padding,
// decoder surfaces, registered backing and swapchains are not inferable.
namespace video_memory {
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
