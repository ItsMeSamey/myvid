#include <QGuiApplication>
#include <QOffscreenSurface>
#include <QOpenGLContext>
#include <QOpenGLExtraFunctions>
#include <QOpenGLFramebufferObject>
#include <QOpenGLShaderProgram>
#include <QOpenGLVertexArrayObject>
#include <QFile>
#include <QImage>
#include <QVector4D>
#include <QMatrix3x3>
#include <set>
#include <array>
#include <algorithm>
#include <chrono>
#include <vector>
#include <cmath>
#include <cstdio>
#include <cstring>

static QByteArray readShader(const char* path, bool es){
    QFile f(QString::fromUtf8(path)); if(!f.open(QIODevice::ReadOnly))return {};
    auto s=f.readAll();
    if(es)s.replace("#version 330 core","#version 300 es\nprecision highp float;\nprecision highp int;");
    return s;
}
int main(int argc,char** argv){
    if(argc!=4)return 2;
    QGuiApplication app(argc,argv);
    QSurfaceFormat fmt;
    const bool gles=qEnvironmentVariableIsSet("MYVID_SHADER_GLES");
    fmt.setRenderableType(gles?QSurfaceFormat::OpenGLES:QSurfaceFormat::OpenGL);
    if(!gles)fmt.setProfile(QSurfaceFormat::CoreProfile);
    fmt.setVersion(3,gles?0:3);
    QOpenGLContext ctx;ctx.setFormat(fmt);
    if(!ctx.create()||ctx.isOpenGLES()!=gles)return 3;
    QOffscreenSurface surface;surface.setFormat(ctx.format());surface.create();
    if(!surface.isValid()||!ctx.makeCurrent(&surface))return 4;
    auto gl=ctx.extraFunctions();
    const char* gpu=reinterpret_cast<const char*>(gl->glGetString(GL_RENDERER));
    if(!gpu||!std::strstr(gpu,"llvmpipe")){fprintf(stderr,"Not isolated llvmpipe: %s\n",gpu?gpu:"unknown");return 5;}
    fprintf(stderr,"Shader regression renderer=%s API=%s\n",gpu,gl->glGetString(GL_VERSION));
    QOpenGLShaderProgram oldShader,newShader,adjustedShader;
    using Clock=std::chrono::steady_clock;
    auto rss=[](){
        QFile file("/proc/self/status");
        if(file.open(QIODevice::ReadOnly))for(;;){
            auto line=file.readLine();
            if(line.isEmpty())break;
            if(line.startsWith("VmRSS:"))return line.mid(6).simplified();
        }
        return QByteArray("unknown");
    };
    unsigned compiled=0;
    for(auto item:{std::pair{&oldShader,argv[2]},std::pair{&newShader,argv[3]},std::pair{&adjustedShader,argv[3]}}) {
        auto vertex=readShader(argv[1],ctx.isOpenGLES()), frag=readShader(item.second,ctx.isOpenGLES());
        if(item.first==&newShader)frag.insert(frag.indexOf('\n')+1,"#define MYVID_NEUTRAL_COLOR 1\n");
        auto before=rss();auto start=Clock::now();
        if(!item.first->addShaderFromSourceCode(QOpenGLShader::Vertex,vertex)||
           !item.first->addShaderFromSourceCode(QOpenGLShader::Fragment,frag)||
           !item.first->link()){
            fprintf(stderr,"%s\n",qPrintable(item.first->log()));return 6;
        }
        fprintf(stderr,"LINK variant=%u ms=%.3f VmRSS %s -> %s\n",compiled++,
                std::chrono::duration<double,std::milli>(Clock::now()-start).count(),before.constData(),rss().constData());
    }
    QOpenGLVertexArrayObject vao;vao.create();
    const bool bench=qEnvironmentVariableIsSet("MYVID_SHADER_BENCH");
    const int W=bench?1920:640,H=bench?1080:480;
    QOpenGLFramebufferObjectFormat ff;ff.setInternalTextureFormat(GL_RGBA8);
    QOpenGLFramebufferObject fbo(QSize(W,H),ff);if(!fbo.isValid())return 7;
    GLuint tex[3];gl->glGenTextures(3,tex);
    std::vector<unsigned char> rgba(257*193*4);
    for(int i=0;i<3;i++){
        gl->glBindTexture(GL_TEXTURE_2D,tex[i]);
        gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
        gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
        gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);
        gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
        for(int y=0;y<193;++y)for(int x=0;x<257;++x){
            auto k=4*(257*y+x);
            rgba[k]=(x+2*y+7*i)%256;
            rgba[k+1]=(x*2+y+i*67)%256;
            rgba[k+2]=(x+71*y+17*i)%256;
            rgba[k+3]=255;
        }
        gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,257,193,0,GL_RGBA,GL_UNSIGNED_BYTE,rgba.data());
    }
    using Adjust=std::array<int,5>;
    auto draw=[&](QOpenGLShaderProgram& shader,int layout, bool popup, bool history,Adjust a,int batch=0,bool uploadAdjustments=true){
        fbo.bind();gl->glViewport(0,0,W,H);gl->glDisable(GL_BLEND);gl->glDisable(GL_DITHER);
        shader.bind();shader.setUniformValue("rgbFrame",0);shader.setUniformValue("backdrop",3);shader.setUniformValue("stackUi",5);shader.setUniformValue("stackResult",6);
        gl->glActiveTexture(GL_TEXTURE0);gl->glBindTexture(GL_TEXTURE_2D,tex[0]);
        gl->glActiveTexture(GL_TEXTURE3);gl->glBindTexture(GL_TEXTURE_2D,tex[1]);
        shader.setUniformValue("planeY",0);shader.setUniformValue("planeUV",2);
        gl->glActiveTexture(GL_TEXTURE2);gl->glBindTexture(GL_TEXTURE_2D,tex[2]);
        const float m[]={1.f,0.f,1.575f,1.f,-.187f,-.468f,1.f,1.856f,0.f};
        shader.setUniformValue("yuvMatrix",QMatrix3x3(m));
        shader.setUniformValue("yuvOffset",QVector3D(.0625f,.5f,.5f));
        shader.setUniformValue("yuvScale",QVector3D(1.16f,1.13f,1.13f));
        shader.setUniformValue("pixelLayout",layout);shader.setUniformValue("historyPass",int(history));shader.setUniformValue("flipVideo",0);
        shader.setUniformValue("videoRect",QVector4D(0,.2f,1,.6f));shader.setUniformValue("sourceRect",QVector4D(0,0,1,1));
        shader.setUniformValue("overlayRect",popup?QVector4D(240.f/W,190.f/H,160.f/W,100.f/H):QVector4D());
        shader.setUniformValue("stripRect",QVector4D());shader.setUniformValue("targetPixels",QVector2D(W,H));
        shader.setUniformValue("overlayRadiusPx",8.f);shader.setUniformValue("outputQuantization",1.f/255.f);
        shader.setUniformValue("backdropTexel",QVector2D(1.f/257,1.f/193));
        if(uploadAdjustments){
        shader.setUniformValue("brightness",a[0]/100.f);shader.setUniformValue("contrast",1.f+a[1]/100.f);
        shader.setUniformValue("saturation",1.f+a[2]/100.f);shader.setUniformValue("gammaValue",float(std::pow(2.,a[3]/100.)));
        shader.setUniformValue("hue",float(a[4]*3.141592653589793/100.));
        }
        shader.setUniformValue("ambientStrength",.8f);shader.setUniformValue("overlayStrength",1.f);
        shader.setUniformValue("historyAlpha",.8f);
        shader.setUniformValue("subtitleVisible",0);shader.setUniformValue("preserveMargins",0);
        vao.bind();
        for(int i=0;i<std::max(batch,1);++i)gl->glDrawArrays(GL_TRIANGLES,0,3);
        vao.release();shader.release();
        if(batch){gl->glFinish();return QImage();}
        return fbo.toImage();
    };
    if(bench){
        for(const bool popup:{false,true}) for(const Adjust a:{Adjust{},Adjust{-19,22,-37,51,-77}}) {
            constexpr int batches=7, draws=8;
            auto sample=[&](QOpenGLShaderProgram& shader) {
                using Clock=std::chrono::steady_clock;
                const auto start=Clock::now();
                draw(shader,1,popup,false,a,draws);
                return std::chrono::duration<double,std::milli>(Clock::now()-start).count()/draws;
            };
            for(int i=0;i<2;++i){sample(oldShader);sample(a==Adjust{}?newShader:adjustedShader);}
            std::array<double,batches> before{},after{};
            for(int i=0;i<batches;++i){
                if(i%2){after[i]=sample(a==Adjust{}?newShader:adjustedShader);before[i]=sample(oldShader);}
                else{before[i]=sample(oldShader);after[i]=sample(a==Adjust{}?newShader:adjustedShader);}
            }
            std::sort(before.begin(),before.end());std::sort(after.begin(),after.end());
            fprintf(stderr,"BENCH popup=%d neutral=%d resolution=%dx%d median_before_ms=%.3f median_after_ms=%.3f ratio=%.3f range_before=%.3f..%.3f range_after=%.3f..%.3f\n",popup,a==Adjust{},W,H,before[3],after[3],after[3]/before[3],before.front(),before.back(),after.front(),after.back());
        }
        gl->glDeleteTextures(3,tex);ctx.doneCurrent();return 0;
    }
    int changedTotal=0,maxDelta=0;
    const Adjust settings[]={{},{27,-13,40,0,0},{0,0,0,-91,0},{0,0,0,0,82},{-19,22,-37,51,-77},{100,-100,-100,-100,100},{-100,100,100,100,-100}};
    for(int layout:{0,1})for(bool popup:{false,true})for(bool history:{false,true}) for(size_t n=0;n<std::size(settings);++n){
        // New ambience, prefilter and gradient noise intentionally differ
        // from the old visual effect. Keep specialization equivalence against
        // the current full-color shader, and independently guard decoded
        // pixels away from effects against the pinned legacy shader.
        auto old=draw(adjustedShader,layout,popup,history,settings[n]),now=draw(n==0?newShader:adjustedShader,layout,popup,history,settings[n]);
        if(old.isNull()||now.isNull())return 8;
        if(!history&&!popup){
            auto legacy=draw(oldShader,layout,false,false,settings[n]);if(legacy.isNull())return 8;
            for(int y=H/4;y<H*3/4;++y)for(int x=0;x<W;++x){
                const auto a=legacy.pixelColor(x,y),b=now.pixelColor(x,y);
                if(qMax(qMax(qAbs(a.red()-b.red()),qAbs(a.green()-b.green())),qAbs(a.blue()-b.blue()))>2)return 12;
            }
        }
        int changed=0,peak=0;
        for(int y=0;y<H;++y)for(int x=0;x<W;++x){
            auto a=old.pixelColor(x,y),b=now.pixelColor(x,y);
            int diff=qMax(qMax(qAbs(a.red()-b.red()),qAbs(a.green()-b.green())),qMax(qAbs(a.blue()-b.blue()),qAbs(a.alpha()-b.alpha())));
            changed+=diff>0; peak=qMax(peak,diff);
        }
        changedTotal+=changed;maxDelta=qMax(maxDelta,peak);
        fprintf(stderr,"layout=%d popup=%d history=%d config=%zu changed=%d peak=%d\n",layout,popup,history,n,changed,peak);
        if(peak>1||((history||n!=0)&&changed)||changed>W*H/1000)return 9;
    }
    const Adjust steps[]={settings[0],settings[1],settings[0],settings[2],settings[2],settings[0],settings[4],settings[0],settings[1]};
    Adjust wanted{}, applied{};
    bool dirty=true;
    size_t adjustWrites=0;
    for(size_t i=0;i<std::size(steps);++i){
        const Adjust next=steps[i];
        if(next!=wanted){wanted=next;dirty=true;}
        const bool neutral=wanted==Adjust{};
        const bool upload=!neutral&&dirty;
        auto image=draw(neutral?newShader:adjustedShader,1,true,false,wanted,0,upload);
        auto expected=draw(neutral?newShader:adjustedShader,1,true,false,wanted);
        if(upload){++adjustWrites;dirty=false;applied=wanted;}
        if(image!=expected||(!neutral&&applied!=wanted))return 10;
    }
    if(adjustWrites!=4)return 11;
    fprintf(stderr,"palette switching steps=%zu effective uniform uploads=%zu; pixel-exact\n",std::size(steps),adjustWrites);
    fprintf(stderr,"shader comparison cases=56 changed-pixels=%d maxDelta=%d\n",changedTotal,maxDelta);
    gl->glDeleteTextures(3,tex);ctx.doneCurrent();return 0;
}
