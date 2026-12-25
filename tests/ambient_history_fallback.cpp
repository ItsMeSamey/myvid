// Focused synthetic offscreen shader probe, no player/decoder/audio/network.
// Link the exact candidate QRC. Render-only GPU use requires separate approval.
#include <QGuiApplication>
#include <QOffscreenSurface>
#include <QOpenGLContext>
#include <QOpenGLExtraFunctions>
#include <QOpenGLFramebufferObject>
#include <QOpenGLShaderProgram>
#include <QOpenGLVertexArrayObject>
#include <QFile>
#include <QImage>
#include <QVector2D>
#include <QVector3D>
#include <QVector4D>
#include <QMatrix3x3>
#include <cstdio>
#include <cstring>
#include <vector>

int main(int argc,char** argv){
    QGuiApplication app(argc,argv);
    QSurfaceFormat fmt;
    if(qEnvironmentVariableIsSet("MYVID_SHADER_GLES")){fmt.setRenderableType(QSurfaceFormat::OpenGLES);fmt.setVersion(3,0);}
    else{fmt.setRenderableType(QSurfaceFormat::OpenGL);fmt.setProfile(QSurfaceFormat::CoreProfile);fmt.setVersion(3,3);}
    QOpenGLContext ctx;ctx.setFormat(fmt);if(!ctx.create())return 1;
    QOffscreenSurface surface;surface.setFormat(ctx.format());surface.create();if(!surface.isValid()||!ctx.makeCurrent(&surface))return 2;
    auto* gl=ctx.extraFunctions();
    const char* gpu=reinterpret_cast<const char*>(gl->glGetString(GL_RENDERER));
    // Default guard refuses hardware. A separate explicitly authorized,
    // isolated hardware wrapper must choose and verify the exact renderer.
    const auto expected=qgetenv("MYVID_FALLBACK_EXPECT_RENDERER");
    if(!gpu||(expected.isEmpty()? !std::strstr(gpu,"llvmpipe") : std::strcmp(gpu,expected.constData())!=0))return 3;
    fprintf(stderr,"MyVid ambient fallback renderer=%s\n",gpu);
    auto read=[&](const char* path){QFile f(path);if(!f.open(QIODevice::ReadOnly))return QByteArray();auto code=f.readAll();if(ctx.isOpenGLES())code.replace("#version 330 core","#version 300 es\nprecision highp float;\nprecision highp int;");return code;};
    auto compile=[&](QOpenGLShaderProgram& p,bool atlas){auto f=read(":/native_video.frag");if(f.isEmpty())return false;
        f.insert(f.indexOf('\n')+1,atlas?"#define MYVID_AMBIENT_ATLAS_PROGRAM 1\n":"#define MYVID_PRESENTATION_ONLY 1\n#define MYVID_NEUTRAL_COLOR 1\n");
        if(!p.addShaderFromSourceCode(QOpenGLShader::Vertex,read(":/native_video.vert"))||!p.addShaderFromSourceCode(QOpenGLShader::Fragment,f)||!p.link()||!p.bind()){fprintf(stderr,"shader link: %s\n",qPrintable(p.log()));return false;}
        // Exactly mirror fusedProgram's sampler layout. Even disabled
        // stack composition retains an active sampler2DArray in the linked
        // program; aliasing it with a sampler2D at unit 0 invalidates draws.
        p.setUniformValue("rgbFrame",0);p.setUniformValue("planeY",0);p.setUniformValue("planeUV",1);p.setUniformValue("planeV",2);
        p.setUniformValue("backdrop",3);p.setUniformValue("bitmapSubtitle",4);p.setUniformValue("stackUi",5);p.setUniformValue("stackResult",6);
        p.setUniformValue("ambientGrid",7);p.setUniformValue("ambientScratch",8);p.setUniformValue("flipVideo",1);p.setUniformValue("sourceRect",QVector4D(0,0,1,1));p.setUniformValue("preserveMargins",0);
        p.release();return true;};
    QOpenGLShaderProgram presentation,atlas;if(!compile(presentation,false)||!compile(atlas,true))return 4;
    QOpenGLVertexArrayObject vao;if(!vao.create())return 5;
    constexpr int W=160,H=120,FW=128,FH=96,HW=3,HH=2,PW=HW*6,PH=HH*6,AW=HW*2+5,AH=HH*2+5;
    QOpenGLFramebufferObjectFormat hf;hf.setInternalTextureFormat(GL_RGBA16F);
    QOpenGLFramebufferObject hist(HW,HH,hf),pre(PW,PH,hf),grid(AW,AH,hf);
    QOpenGLFramebufferObjectFormat rgba;rgba.setInternalTextureFormat(GL_RGBA8);
    QOpenGLFramebufferObject out(W,H,rgba);if(!hist.isValid()||!pre.isValid()||!grid.isValid()||!out.isValid())return 6;
    GLuint plane[2];gl->glGenTextures(2,plane);
    auto bindTex=[&](int unit,GLuint tex){gl->glActiveTexture(GL_TEXTURE0+unit);gl->glBindTexture(GL_TEXTURE_2D,tex);gl->glBindSampler(unit,0);};
    auto filter=[&](int unit,GLuint tex){bindTex(unit,tex);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);};
    filter(3,hist.texture());filter(3,pre.texture());filter(7,grid.texture());
    gl->glDisable(GL_BLEND);gl->glDisable(GL_SCISSOR_TEST);gl->glDisable(GL_DITHER);gl->glDisable(GL_DEPTH_TEST);gl->glPixelStorei(GL_UNPACK_ALIGNMENT,1);
    const QVector4D fit(0,.25f,1,.5f);
    auto common=[&](QOpenGLShaderProgram& p){p.setUniformValue("videoRect",fit);p.setUniformValue("targetPixels",QVector2D(W,H));p.setUniformValue("backdropTexel",QVector2D(1.f/HW,1.f/HH));};
    auto draw=[&](QOpenGLShaderProgram& p,QOpenGLFramebufferObject& dst,int width,int height,int pass){
        if(!dst.bind()){fprintf(stderr,"AMBIENT_FIXTURE_DRAW_ERROR pass=%d framebuffer bind %dx%d\n",pass,width,height);return false;}
        if(!p.bind()){fprintf(stderr,"AMBIENT_FIXTURE_DRAW_ERROR pass=%d program bind: %s\n",pass,qPrintable(p.log()));return false;}
        gl->glViewport(0,0,width,height);p.setUniformValue("historyPass",pass);vao.bind();
        const auto before=gl->glGetError();
        if(before!=GL_NO_ERROR){fprintf(stderr,"AMBIENT_FIXTURE_DRAW_ERROR pass=%d setup GL=0x%x\n",pass,unsigned(before));vao.release();p.release();return false;}
        gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();p.release();const auto after=gl->glGetError();
        if(after!=GL_NO_ERROR)fprintf(stderr,"AMBIENT_FIXTURE_DRAW_ERROR pass=%d draw GL=0x%x\n",pass,unsigned(after));
        return after==GL_NO_ERROR;
    };
    // Identical flat but strongly chromatic source in both actual normalized
    // upload formats; P010 uses the real 10-bit storage shift.
    for(bool ten:{false,true}){
        const int bits=ten?10:8,scale=ten?4:1,shift=ten?6:0;
        auto code=[&](int n){return static_cast<unsigned short>((n*scale)<<shift);};
        filter(0,plane[0]);
        if(ten){std::vector<unsigned short> y(FW*FH,code(150));gl->glTexImage2D(GL_TEXTURE_2D,0,GL_R16,FW,FH,0,GL_RED,GL_UNSIGNED_SHORT,y.data());}
        else{std::vector<unsigned char> y(FW*FH,150);gl->glTexImage2D(GL_TEXTURE_2D,0,GL_R8,FW,FH,0,GL_RED,GL_UNSIGNED_BYTE,y.data());}
        filter(1,plane[1]);
        if(ten){std::vector<unsigned short> uv(FW*FH/2);for(size_t i=0;i<uv.size();i+=2){uv[i]=code(75);uv[i+1]=code(200);}gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RG16,FW/2,FH/2,0,GL_RG,GL_UNSIGNED_SHORT,uv.data());}
        else{std::vector<unsigned char> uv(FW*FH/2);for(size_t i=0;i<uv.size();i+=2){uv[i]=75;uv[i+1]=200;}gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RG8,FW/2,FH/2,0,GL_RG,GL_UNSIGNED_BYTE,uv.data());}
        if(gl->glGetError()!=GL_NO_ERROR)return 7;
        if(!presentation.bind())return 8;
        common(presentation);presentation.setUniformValue("pixelLayout",1);presentation.setUniformValue("sourceTenBit",int(ten));
        // Match production's limited-range BT.709 affine transform.
        constexpr float kr=.2126f,kb=.0722f,kg=1-kr-kb;const float m[]={1,0,2*(1-kr),1,-2*kb*(1-kb)/kg,-2*kr*(1-kr)/kg,1,2*(1-kb),0};
        presentation.setUniformValue("yuvMatrix",QMatrix3x3(m));float storage=ten?65535.f:255.f,unit=float(scale<<shift);
        presentation.setUniformValue("yuvOffset",QVector3D(16*unit/storage,128*unit/storage,128*unit/storage));
        presentation.setUniformValue("yuvScale",QVector3D(storage/(219*unit),storage/(224*unit),storage/(224*unit)));
        gl->glUniform2i(presentation.uniformLocation("framePixels"),FW,FH);gl->glUniform2i(presentation.uniformLocation("prefilterPixels"),PW,PH);
        presentation.setUniformValue("outputQuantization",1.f/255.f);presentation.setUniformValue("overlayStrength",0.f);presentation.setUniformValue("historyAlpha",1.f);presentation.release();
        bindTex(0,plane[0]);bindTex(1,plane[1]);
        if(!draw(presentation,pre,PW,PH,3))return 9;
        bindTex(3,pre.texture());if(!presentation.bind())return 10;presentation.setUniformValue("prefilterEnabled",1);presentation.release();
        if(!draw(presentation,hist,HW,HH,1))return 11;
        // Production atlas split: reuse committed area attachment as scratch.
        bindTex(3,hist.texture());bindTex(8,0);if(!atlas.bind())return 12;common(atlas);atlas.setUniformValue("ambientAxis",1);atlas.release();
        if(!draw(atlas,pre,HW,AH,7))return 13;
        bindTex(8,pre.texture());if(!draw(atlas,grid,AW,AH,6))return 14;bindTex(8,0);
        auto present=[&](bool missing,bool useAtlas,float strength,GLuint history,GLuint atlasTex){bindTex(0,plane[0]);bindTex(1,plane[1]);bindTex(3,history);bindTex(7,atlasTex);if(!presentation.bind())return QImage();presentation.setUniformValue("ambientHistoryMissing",int(missing));presentation.setUniformValue("ambientGridEnabled",int(useAtlas));presentation.setUniformValue("ambientStrength",strength);presentation.release();if(!draw(presentation,out,W,H,0))return QImage();return out.toImage();};
        auto normal=present(false,true,.8f,hist.texture(),grid.texture());
        auto noAtlas=present(false,false,.8f,hist.texture(),0); // valid history, failed/unavailable atlas
        auto fallback=present(true,true,.8f,0,0); // deliberately unavailable history AND atlas
        auto off=present(true,true,0,0,0);
        if(normal.isNull()||noAtlas.isNull()||fallback.isNull()||off.isNull())return 15;
        // The middle of each margin is outside the edge feather. Require
        // visible chroma, same video center, disabled exact black, and close
        // agreement on a flat frame. No screenshot/user-media readback.
        auto check=[&](int y){auto a=normal.pixelColor(W/2,y),b=fallback.pixelColor(W/2,y),c=off.pixelColor(W/2,y);return a.red()>50&&b.red()>50&&a.red()-a.blue()>25&&b.red()-b.blue()>25&&qAbs(a.red()-b.red())<=3&&qAbs(a.green()-b.green())<=3&&qAbs(a.blue()-b.blue())<=3&&c.red()==0&&c.green()==0&&c.blue()==0;};
        auto checkNoAtlas=[&](int y){auto a=normal.pixelColor(W/2,y),b=noAtlas.pixelColor(W/2,y);return b.red()>50&&b.red()-b.blue()>25&&qAbs(a.red()-b.red())<=3&&qAbs(a.green()-b.green())<=3&&qAbs(a.blue()-b.blue())<=3;};
        if(!checkNoAtlas(8)||!checkNoAtlas(H-9)||normal.pixelColor(W/2,H/2)!=noAtlas.pixelColor(W/2,H/2))return 19;
        if(!check(8)||!check(H-9)||normal.pixelColor(W/2,H/2)!=fallback.pixelColor(W/2,H/2)||normal.pixelColor(W/2,H/2)!=off.pixelColor(W/2,H/2))return 16;
        // Valid black history remains black outside edge feather: never
        // infer missing state from pixel color or content brightness.
        if(!hist.bind())return 17;gl->glViewport(0,0,HW,HH);gl->glClearColor(0,0,0,1);gl->glClear(GL_COLOR_BUFFER_BIT);
        auto black=present(false,false,.8f,hist.texture(),0);if(black.isNull()||black.pixelColor(W/2,8).red()!=0||black.pixelColor(W/2,H-9).red()!=0)return 18;
        fprintf(stderr,"AMBIENT_HISTORY_FALLBACK %d-bit main+atlas, missing atlas raw history, invalid direct, disabled black, valid-black unchanged PASS\n",bits);
    }
    gl->glDeleteTextures(2,plane);
    return 0;
}
