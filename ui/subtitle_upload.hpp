#pragma once
#include <QtGui/qopengl.h>
#include <cmath>
#include <cstdint>

namespace subtitle_upload {
// One synchronous attempt per native cue, one retry only after a truly
// new successful video upload. Visibility/renderer retirement resets the
// admission; repeated paints of a paused still never earn another attempt.
class Admission {
    std::uint64_t cue_=0,failedUpload_=0;
    unsigned failures_=0;
    bool terminal_=false;
public:
    constexpr void reset(){cue_=failedUpload_=0;failures_=0;terminal_=false;}
    constexpr bool seen()const{return cue_!=0;}
    constexpr bool admits(std::uint64_t cue,std::uint64_t upload){
        if(cue_!=cue){reset();cue_=cue;}
        return cue_&&!terminal_&&(failures_==0||(failures_==1&&upload>failedUpload_));
    }
    constexpr void finish(){terminal_=true;}
    constexpr void fail(std::uint64_t upload){
        failedUpload_=upload;
        if(failures_<2)++failures_;
        if(failures_==2)terminal_=true;
    }
};
inline bool validCue(std::uint64_t id,const void* data,unsigned w,unsigned h,
                     float x,float y,float rw,float rh){
    return id&&data&&w&&h&&std::uint64_t(w)*h<=4u*1024*1024&&
        std::isfinite(x)&&std::isfinite(y)&&std::isfinite(rw)&&std::isfinite(rh)&&rw>0&&rh>0;
}
enum class Result{Committed,Unsupported,Failed};

// A synchronous texture transaction over the existing owned name. No
// extra image or scratch texture: same extent uses SubImage, new extent
// replaces storage. Only an upload+restore receipt commits dimensions.
// On an error after touching the candidate it cannot be trusted or reused.
// Preserve unrelated binding, PBO and unpack parameters on every exit
// after mutation. If the previous binding itself is a failed owned name,
// its deletion naturally clears it; it is never rebound as a stale owner.
template<class Gl>
Result upload(Gl* gl,GLuint& texture,unsigned& width,unsigned& height,
              unsigned w,unsigned h,const void* data){
    if(!w||!h||!data||std::uint64_t(w)*h>4u*1024*1024)return Result::Unsupported;
    // A prior unconsumed GL error is not a valid new upload receipt.
    if(gl->glGetError()!=GL_NO_ERROR)return Result::Failed;
    GLint maximum=0,binding=0,row=0,align=0,skipRows=0,skipPixels=0,unpack=0;
    gl->glGetIntegerv(GL_MAX_TEXTURE_SIZE,&maximum);
    if(gl->glGetError()!=GL_NO_ERROR||maximum<1)return Result::Failed;
    if(w>unsigned(maximum)||h>unsigned(maximum))return Result::Unsupported;
    gl->glGetIntegerv(GL_TEXTURE_BINDING_2D,&binding);
    gl->glGetIntegerv(GL_UNPACK_ROW_LENGTH,&row);
    gl->glGetIntegerv(GL_UNPACK_ALIGNMENT,&align);
    gl->glGetIntegerv(GL_UNPACK_SKIP_ROWS,&skipRows);
    gl->glGetIntegerv(GL_UNPACK_SKIP_PIXELS,&skipPixels);
    gl->glGetIntegerv(GL_PIXEL_UNPACK_BUFFER_BINDING,&unpack);
    if(gl->glGetError()!=GL_NO_ERROR)return Result::Failed;

    GLuint candidate=texture;
    const bool fresh=!candidate;
    if(fresh)gl->glGenTextures(1,&candidate);
    bool ok=gl->glGetError()==GL_NO_ERROR&&candidate!=0;
    if(ok){
        gl->glBindTexture(GL_TEXTURE_2D,candidate);
        if(fresh){
            gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
            gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
            gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);
            gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
        }
        gl->glBindBuffer(GL_PIXEL_UNPACK_BUFFER,0);
        gl->glPixelStorei(GL_UNPACK_ROW_LENGTH,0);
        gl->glPixelStorei(GL_UNPACK_ALIGNMENT,1);
        gl->glPixelStorei(GL_UNPACK_SKIP_ROWS,0);
        gl->glPixelStorei(GL_UNPACK_SKIP_PIXELS,0);
        ok=gl->glGetError()==GL_NO_ERROR;
        if(ok){
            if(!fresh&&w==width&&h==height)
                gl->glTexSubImage2D(GL_TEXTURE_2D,0,0,0,w,h,GL_RGBA,GL_UNSIGNED_BYTE,data);
            else
                gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,w,h,0,GL_RGBA,GL_UNSIGNED_BYTE,data);
            ok=gl->glGetError()==GL_NO_ERROR;
        }
    }
    // Never short-circuit the restoration or its validation on a prior
    // operation failure. A bad restore also defeats the receipt.
    gl->glPixelStorei(GL_UNPACK_ROW_LENGTH,row);
    gl->glPixelStorei(GL_UNPACK_ALIGNMENT,align);
    gl->glPixelStorei(GL_UNPACK_SKIP_ROWS,skipRows);
    gl->glPixelStorei(GL_UNPACK_SKIP_PIXELS,skipPixels);
    gl->glBindBuffer(GL_PIXEL_UNPACK_BUFFER,GLuint(unpack));
    gl->glBindTexture(GL_TEXTURE_2D,GLuint(binding));
    const bool restored=gl->glGetError()==GL_NO_ERROR;
    if(!ok||!restored){
        if(candidate)gl->glDeleteTextures(1,&candidate);
        texture=0;width=height=0;
        return Result::Failed;
    }
    texture=candidate;width=w;height=h;
    return Result::Committed;
}
}
