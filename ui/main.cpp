#include <QWindow>
#include <QtWidgets>
#include <QOpenGLWidget>
#include <QOpenGLContext>

#include <QOpenGLFunctions>
#include <QOpenGLExtraFunctions>
#include <QOpenGLFramebufferObject>
#include "video_program.hpp"
#include <QOpenGLVertexArrayObject>

#include <memory>
#include <QtConcurrent>
#include <QSet>
#include <QScopedValueRollback>
#include <functional>
#include <clocale>
#include <cmath>
#include <chrono>
#include <cstdint>
#include <cstring>
#include <cstdio>
#include <utility>
#include <sys/socket.h>
#include <sys/un.h>
#include <poll.h>
#include <unistd.h>
#include <cerrno>
#include <array>
#include <sys/stat.h>
#include "controls.hpp"
#include "ui_controls_abi.hpp"
#include "ui_presentation_abi.hpp"
#include "model_abi.hpp"
#include "compact_effects.hpp"
#include "ambient_temporal.hpp"
#include "effect_retry.hpp"
#include "presentation_receipt.hpp"
#include "subtitle_upload.hpp"
#include "video_memory.hpp"
#include "idle_reclaim.hpp"
#include <smallthingz/desktop_theme.hpp>
#include "wheel_peer.hpp"
#include <smallthingz/thin_scroll_style.hpp>
#include <smallthingz/myvid/subtitle_label.hpp>
#include <smallthingz/myvid/frost_chrome.hpp>
#include <smallthingz/myvid/application_styles.hpp>
#include <smallthingz/myvid/player_chrome.hpp>
#include <smallthingz/myvid/queue_effects.hpp>
#include <smallthingz/myvid/settings_panels.hpp>
#include <smallthingz/myvid/menu_panels.hpp>
#include <smallthingz/myvid/subtitle_search_panel.hpp>
#include <smallthingz/myvid/subtitle_appearance_panel.hpp>
using smallthingz::myvid::SubtitleLabel;
using smallthingz::myvid::frostPalette;
using smallthingz::myvid::frostTint;
using smallthingz::myvid::frostPanel;
using smallthingz::myvid::FrostBar;
using smallthingz::myvid::FrostOverlay;
using smallthingz::myvid::MenuRow;
using smallthingz::myvid::FrostHints;
#include "mpris.hpp"
#include "media_sources.hpp"
#include "mpris_artwork.hpp"
#ifdef MYVID_QA
#define QA_ONLY(...) __VA_ARGS__
#define QA_ENV_SET(name) qEnvironmentVariableIsSet(name)
#else
#define QA_ONLY(...)
#define QA_ENV_SET(name) false
#endif
static constexpr char appVersion[]="0.1.0";
extern "C" {
void* my_new(); void my_drop(void*);
void my_video_expect(void*,bool); void my_video_subtitle_viewport(void*,unsigned,unsigned); bool my_video_presented(void*,uint64_t); bool my_video_suspend(void*); bool my_video_parked_frame(void*); bool my_video_hidden_park_ready(void*);
uint64_t my_seek(void*,const char*,const char*);
uint64_t my_seek_for_serial(void*,const char*,const char*,uint64_t);
bool my_video_frame_waiting(void*); int my_display_fd(void*); void my_display_drain(void*);
int my_idle_ui_fd(void*); void my_idle_ui_drain(void*);
bool my_video_memory_stats(void*,video_memory::CoreMemory*,size_t);
uint64_t my_video_cpu_rgba_scratch_pitched_bytes(const void*);
void my_video_set_rgba_reuse(void*,bool);
struct NativeFrameInfo { unsigned width,height,ten_bit; double pts; void* context; unsigned software,full_range; float kr,kb; uint64_t epoch; unsigned layout,shift,dma_buf; double sample_aspect; };
static_assert(sizeof(NativeFrameInfo)==80&&offsetof(NativeFrameInfo,sample_aspect)==72,"NativeFrameInfo ABI");
void* my_video_renderer_new(void*,bool); void my_video_enable_desktop_packed_rgb(void*);
int my_video_next(void*,NativeFrameInfo*);
bool my_video_pending(void*);
bool my_video_surface_current(void*,uint64_t);
int my_video_upload(void*,unsigned,unsigned,unsigned);
void my_video_release_textures(void*);
void my_video_enable_dmabuf(void*); void my_video_sampled(void*);
bool my_video_idle_current(void*); void my_video_reclaim_idle(void*);
void my_video_renderer_drop(void*);
struct NativeSubtitleInfo { uint64_t id; unsigned width,height; float x,y,w,h; const uint8_t* rgba; };
int my_video_subtitle(void*,NativeSubtitleInfo*); bool my_video_subtitle_receipt_current(const void*,uint64_t);
int my_cmd(void*,const char*,const char*,const char*);
char* my_prop(void*,const char*); void my_free(char*);
int my_open_sources(void*,const char* const*,size_t,bool); int my_enqueue_sources(void*,const char* const*,size_t,bool); int my_restart(void*); void my_loaded(void*);
char* my_sub_defaults(const char*,const char*,bool);
char* my_sub_hash(const char*);
char* my_sub_search(const char*,const char*,const char*,const char*,const char*,bool,uint32_t);
int my_sub_attach(void*,const char*,uint64_t);
char* my_sub_download(const char*); char* my_sub_configure(const char*,const char*,const char*);
}
static qint64 myvidPerfMonotonicNs(){
 return qint64(std::chrono::duration_cast<std::chrono::nanoseconds>(
  std::chrono::steady_clock::now().time_since_epoch()).count());
}
static QString take(char* p){QString s=QString::fromUtf8(p);my_free(p);return s;}
// Typed source list: never rejoin a local path as newline-delimited text.
static QStringList clipboardSources(const QMimeData* mime){return media_sources::fromMime(mime,false).values;}
static int dispatchSources(void* player,const QStringList& sources,bool forward,bool append){
 if(sources.isEmpty())return -1;
 QList<QByteArray> data;QList<const char*> pointers;data.reserve(sources.size());pointers.reserve(sources.size());
 for(const auto& source:sources){
  if(source.isEmpty()||source.contains(QChar::Null))return -1;
  const auto wire=source.toUtf8();if(QString::fromUtf8(wire)!=source)return -1;
  data.append(wire);
 }
 for(const auto& value:data)pointers.append(value.constData());
 return append?my_enqueue_sources(player,pointers.constData(),size_t(pointers.size()),forward):
               my_open_sources(player,pointers.constData(),size_t(pointers.size()),forward);
}
// MyWM intentionally scales wheel v120 for ordinary scrolling apps.
// For media volume use its physical detent count. Other compositors and
// touchpad gestures retain their native deltas; no per-event config I/O.
class PhysicalWheelScale {
 static constexpr int one=1000000;
 struct Socket {
  int fd=-1;
  ~Socket(){if(fd>=0)::close(fd);}
  Socket()=default;Socket(const Socket&)=delete;Socket& operator=(const Socket&)=delete;
 };
 // One total deadline for connect, send and response. Never wait on the GUI
 // thread or an input event; a stalled compositor cannot stall the controls.
 static bool ready(int fd,short events,QDeadlineTimer& deadline){
  while(deadline.remainingTime()>0){
   pollfd p{fd,events,0};const auto n=::poll(&p,1,int(deadline.remainingTime()));
   if(n>0)return (p.revents&events)!=0;
   if(n==0||errno!=EINTR)return false;
  }
  return false;
 }
 static bool connectTo(Socket& socket,const QString& path,QDeadlineTimer& deadline,ucred& peer){
  const auto name=QFile::encodeName(path);sockaddr_un addr{};addr.sun_family=AF_UNIX;
  if(name.isEmpty()||name.size()>=qsizetype(sizeof(addr.sun_path))||name.contains('\0'))return false;
  memcpy(addr.sun_path,name.constData(),size_t(name.size()));
  socket.fd=::socket(AF_UNIX,SOCK_STREAM|SOCK_CLOEXEC|SOCK_NONBLOCK,0);
  if(socket.fd<0)return false;
  if(::connect(socket.fd,reinterpret_cast<const sockaddr*>(&addr),sizeof(addr))<0){
   if(errno!=EINPROGRESS||!ready(socket.fd,POLLOUT,deadline))return false;
   int error=0;socklen_t len=sizeof(error);
   if(::getsockopt(socket.fd,SOL_SOCKET,SO_ERROR,&error,&len)<0||error)return false;
  }
  socklen_t len=sizeof(peer);
  return ::getsockopt(socket.fd,SOL_SOCKET,SO_PEERCRED,&peer,&len)==0&&len==sizeof(peer)&&peer.uid==geteuid()&&peer.pid>0;
 }
 struct Result {bool identified=false;int factor=0;};
 static Result query(const QString& display,const QString& control){
  QDeadlineTimer deadline(500);
  Socket wayland,ipc;ucred wl{},ctl{};
  if(!connectTo(wayland,display,deadline,wl)||!connectTo(ipc,control,deadline,ctl)||wl.pid!=ctl.pid)return {};
  // Process identity is checked only here in the asynchronous authority
  // lookup; the wheel event path never reads /proc or a configuration file.
  if(!mywmWheelPeer(wl,ctl))return {};
  const Result unavailable{true,0};
  constexpr char request[]="{\"action\":\"settings\"}\n";
  qsizetype sent=0;
  while(sent<qsizetype(sizeof(request)-1)){
   if(!ready(ipc.fd,POLLOUT,deadline))return unavailable;
   const auto n=::send(ipc.fd,request+sent,sizeof(request)-1-size_t(sent),MSG_NOSIGNAL);
   if(n>0)sent+=n;else if(n==0||(errno!=EINTR&&errno!=EAGAIN&&errno!=EWOULDBLOCK))return unavailable;
  }
  QByteArray bytes;char chunk[512];
  while(bytes.size()<65536){
   if(!ready(ipc.fd,POLLIN,deadline))return unavailable;
   const auto n=::recv(ipc.fd,chunk,sizeof(chunk),0);
   if(n<=0){if(n<0&&(errno==EINTR||errno==EAGAIN||errno==EWOULDBLOCK))continue;return unavailable;}
   bytes.append(chunk,n);const auto end=bytes.indexOf('\n');
   if(end<0)continue;
   const auto response=QJsonDocument::fromJson(bytes.left(end)).object();
   if(!response.value("ok").toBool())return unavailable;
   int found=0;
   for(const auto& value:response.value("result").toArray()){
    const auto row=value.toString();const auto eq=row.indexOf('=');
    if(eq<0||row.left(eq).trimmed()!="mouse_scroll_multiplier")continue;
    bool ok=false;const double n=row.mid(eq+1).trimmed().toDouble(&ok);
    if(found||!ok||!std::isfinite(n)||n<.01||n>20)return unavailable;
    // Quantize the actual reported double before ppm representation,
    // avoiding a rounding-boundary mismatch with MyWM's wire v120.
    found=qRound(qRound(n*120.0)*(one/120.0));
   }
   return {true,found};
  }
  return unavailable;
 }
 std::unique_ptr<QFutureWatcher<Result>> request;
 std::unique_ptr<QFileSystemWatcher> watch;
 QString display,control,file,dir,parent,runtime;
 int factor=one;bool pending=false,busy=false;unsigned initialRetries=0;
 std::array<int,64> queued{};size_t queuedCount=0;
 using SocketIdentity=std::pair<dev_t,ino_t>;
 SocketIdentity controlIdentity{};
 SocketIdentity identity()const{
  struct stat st{};return ::lstat(QFile::encodeName(control).constData(),&st)==0&&S_ISSOCK(st.st_mode)?SocketIdentity{st.st_dev,st.st_ino}:SocketIdentity{};
 }
 void deliverQueued(){
  const auto count=queuedCount;if(!count)return;
  const auto events=queued;queuedCount=0;
  if(!resolved)return;
  for(size_t i=0;i<count;++i)resolved(events[i],factor);
 }
 void paths(){
  if(QFileInfo::exists(dir)){
   if(!watch->directories().contains(dir))watch->addPath(dir);
   if(watch->directories().contains(parent))watch->removePath(parent);
  }else if(QFileInfo::exists(parent)&&!watch->directories().contains(parent))watch->addPath(parent);
  if(QFileInfo::exists(file)&&!watch->files().contains(file))watch->addPath(file);
 }
 void refresh(){
  if(busy){pending=true;return;}
  pending=false;busy=true;
  request->setFuture(QtConcurrent::run([display=display,control=control]{return query(display,control);}));
 }
public:
 PhysicalWheelScale(){
  if(!QGuiApplication::platformName().startsWith("wayland")||qEnvironmentVariableIsSet("WAYLAND_SOCKET"))return;
  runtime=qEnvironmentVariable("XDG_RUNTIME_DIR");const auto name=qEnvironmentVariable("WAYLAND_DISPLAY",QStringLiteral("wayland-0"));
  if(runtime.isEmpty()||name.isEmpty()||name.contains('/'))return;
  display=runtime+"/"+name;control=runtime+"/mywm-"+name+".ctl";
  if(!QFileInfo::exists(control))return;
  request=std::make_unique<QFutureWatcher<Result>>();factor=0; // do not guess the first physical notch
  QObject::connect(request.get(),&QFutureWatcher<int>::finished,request.get(),[this]{
   const auto live=request->result();busy=false;
   // A verified compositor with an unavailable response remains distinct
   // from stock Wayland. Register event-driven recovery even on the first
   // failed settings reply; never overwrite an existing verified value.
   if(live.identified&&!watch){
    dir=QStandardPaths::writableLocation(QStandardPaths::GenericConfigLocation)+"/mywm";file=dir+"/input.conf";
    parent=QFileInfo(dir).absolutePath();watch=std::make_unique<QFileSystemWatcher>();
    controlIdentity=identity();watch->addPath(runtime);
    auto changed=[this]{paths();refresh();};
    QObject::connect(watch.get(),&QFileSystemWatcher::fileChanged,watch.get(),changed);
    QObject::connect(watch.get(),&QFileSystemWatcher::directoryChanged,watch.get(),[this,changed](const QString& path){
     if(path!=runtime){changed();return;}
     const auto current=identity();if(current!=controlIdentity){controlIdentity=current;refresh();}
    });
    paths();
    if(initialRetries++==0)pending=true; // cover startup race / one failed reply
   }
   if(live.factor){factor=live.factor;deliverQueued();}
   else if(!live.identified&&!watch&&!factor){factor=one;deliverQueued();}

   if(pending)refresh();
  });
  refresh();
 }
 std::function<void(int,int)> resolved;
 void cancelDeferred(){queuedCount=0;}
 void defer(int angle){
  if(!angle)return;
  // Preserve packet order and per-event clamp semantics. This bounded
  // startup FIFO is never used once the compositor reply is known.
  if(queuedCount<queued.size())queued[queuedCount++]=angle;
 }
 static bool physicalEvent(const QWheelEvent* event){
  if(event->phase()!=Qt::NoScrollPhase||event->angleDelta().isNull())return false;
  if(const auto* device=event->pointingDevice();device&&device->type()==QInputDevice::DeviceType::TouchPad)return false;
  return true;
 }
 int multiplier(const QWheelEvent* event)const{return physicalEvent(event)?factor:one;}
};
enum class RenderPass { Presentation=0, Reduce=1, Prefilter=3, Edge=8 };
static std::unique_ptr<VideoProgram> fusedProgram(QOpenGLContext* ctx,bool neutral=false,RenderPass pass=RenderPass::Presentation){
 auto program=std::make_unique<VideoProgram>();
 auto source=[&](const char* path){QFile f(path);if(!f.open(QIODevice::ReadOnly))return QByteArray();auto code=f.readAll();if(ctx->isOpenGLES())code.replace("#version 330 core","#version 300 es\nprecision highp float;\nprecision highp int;");return code;};
 auto vert=source(":/native_video.vert"),frag=source(":/native_video.frag");
 const auto selection=QByteArray("#define MYVID_RENDER_PASS ")+QByteArray::number(int(pass))+"\n";
 if(!vert.isEmpty())vert.insert(vert.indexOf('\n')+1,selection);
 if(!frag.isEmpty()){
  frag.insert(frag.indexOf('\n')+1,selection);
  frag.insert(frag.indexOf('\n')+1,"#define MYVID_PRESENTATION_ONLY 1\n");
  if(neutral)frag.insert(frag.indexOf('\n')+1,"#define MYVID_NEUTRAL_COLOR 1\n");
 }
 if(!program->addShaderFromSourceCode(QOpenGLShader::Vertex,vert)||!program->addShaderFromSourceCode(QOpenGLShader::Fragment,frag)||!program->link()){qWarning()<<program->log();return {};}
 if(!program->bind())return {};
 // These uniforms never change for this linked presentation program.
 program->setUniformValue("rgbFrame",0);program->setUniformValue("planeY",0);
 program->setUniformValue("planeUV",1);program->setUniformValue("planeV",2);
 program->setUniformValue("backdrop",3);program->setUniformValue("bitmapSubtitle",4);program->setUniformValue("ambientGrid",7);program->setUniformValue("compactScene",7);program->setUniformValue("ambientScratch",8);program->setUniformValue("embeddedState",9);
 program->setUniformValue("flipVideo",1);program->setUniformValue("sourceRect",QVector4D(0,0,1,1));
 program->setUniformValue("preserveMargins",0);
 // Reduction is either an opaque overlay or opaque one-shot artwork.
 // Ambient temporal blending is owned separately by the edge strip.
 if(pass==RenderPass::Reduce){
  program->setUniformValue(program->u.historyAlpha,1.f);
  program->setUniformValue(program->u.compactOverlay,1);
 }
 if(pass==RenderPass::Presentation){
  program->setUniformValue("backdropPhase",0);program->setUniformValue("ambientGridEnabled",0);
  program->setUniformValue("compactAmbientScene",0);
 }
 program->release();
 return program;
}
// Optional passes cache successful programs for this GL context. Their
// effect owner's existing bounded admission gates every factory call.
using EffectProgram=effect_retry::ProgramSlot<VideoProgram>;
#ifdef MYVID_QA
struct MeasuredStage {
 quint64 count=0, nanos=0, longest=0, overFrame=0;
 void add(quint64 n){++count;nanos+=n;longest=qMax(longest,n);overFrame+=n>16666667;}
 QJsonObject json()const{return {{"count",qint64(count)},{"total_ns",qint64(nanos)},
     {"max_ns",qint64(longest)},{"over_16_7ms",qint64(overFrame)}};}
};
struct MeasureStage {
 MeasuredStage* stage;
 std::chrono::steady_clock::time_point started;
 explicit MeasureStage(MeasuredStage* stage):stage(stage){
  if(stage)started=std::chrono::steady_clock::now();
 }
 ~MeasureStage(){
  if(stage)stage->add(std::chrono::duration_cast<std::chrono::nanoseconds>(
      std::chrono::steady_clock::now()-started).count());
 }
};
#endif
// An explicitly blank presentation has no authoritative still. A stale
// ordinary upload's GL allocation can be released only after the pending
// importer path has returned, never while its epoch is still current.
constexpr bool retireBlankPlanes(bool haveFrame,bool importBusy,bool dmaBuf,bool currentEpoch,bool allocated){
 return !haveFrame&&!importBusy&&!dmaBuf&&!currentEpoch&&allocated;
}
static_assert(retireBlankPlanes(false,false,false,false,true));
static_assert(!retireBlankPlanes(true,false,false,false,true));
static_assert(!retireBlankPlanes(false,true,false,false,true));
static_assert(!retireBlankPlanes(false,false,true,false,true));
static_assert(!retireBlankPlanes(false,false,false,true,true));
static_assert(!retireBlankPlanes(false,false,false,false,false));
class NativeSurface {
public:
 void* renderer=nullptr;
 std::unique_ptr<QOpenGLFramebufferObject> history,prefilter;
 std::array<std::unique_ptr<QOpenGLFramebufferObject>,2> embedded;
 unsigned embeddedRead=0;quint64 embeddedEpoch=0,embeddedUpload=0;
 int edgeMode=0;QElapsedTimer edgeClock;
 QSize embeddedSize,edgeTarget;QVector4D embeddedRect;
 bool embeddedReady=false,edgePacked=true,heldEncodedProof=false,edgeSuppressed=false;
 effect_retry::EdgeGate edgeRetry;effect_retry::CompactGate compactRetry;effect_retry::CompactErrorFence compactErrors;
 QA_ONLY(bool testFailEdge=false;)
 void invalidateEmbedded(){embeddedReady=false;embeddedEpoch=0;embeddedUpload=0;edgeSuppressed=false;edgeClock.invalidate();}
 void clearEmbedded(){embedded[0].reset();embedded[1].reset();heldEncodedProof=false;invalidateEmbedded();}
 bool currentEncodedProof(bool exactGeometry=true)const{
  return effect_retry::holdEncodedProof(haveFrame&&!clearFrame&&planes[0],ambient,embeddedReady,edgeSuppressed,
      embeddedEpoch!=0&&embeddedEpoch==info.epoch&&embeddedUpload==uploads&&embeddedSize==QSize(info.width,info.height),
      exactGeometry,embedded[embeddedRead]&&embedded[embeddedRead]->isValid());
 }
 bool onlyHeldEncodedProof()const{
  return heldEncodedProof&&currentEncodedProof()&&!embedded[1-embeddedRead];
 }
 // A source/representation boundary retires temporal state and the failure
 // admission, not the valid GL allocations or known 4-byte format fallback.
 void resetEffectAdmission(){edgeRetry.reset();compactRetry.reset();invalidateEmbedded();resetHistory=true;}
 static bool prepareEffectAllocation(QOpenGLExtraFunctions* gl,const char* pass){
  // Only at a new/retry allocation: consume a bounded prior error queue,
  // report its first code, and reject a context that stays in error. The
  // following owned pass still validates its own allocation and draw.
  for(int i=0;i<8;++i){const auto error=gl->glGetError();if(error==GL_NO_ERROR)return true;
   if(i==0)qWarning()<<"MyVid: prior GL error before"<<pass<<quint32(error);}
  return false;
 }
 template<class Programs>
 bool updateEmbedded(QOpenGLExtraFunctions* gl,Programs&& programs,QOpenGLVertexArrayObject& vao,bool enabled,bool suppress,bool staticFrame,QVector4D rect,int knownAxis,QSize physicalTarget){
  if(!enabled){clearEmbedded();return false;}
  const QSize dims(info.width,info.height);
  const bool geometryChanged=embeddedRect!=rect||edgeTarget!=physicalTarget||edgeMode!=knownAxis;
  const bool sameStream=effect_retry::sameDetectorStream(embeddedReady,embeddedEpoch!=0&&embeddedEpoch==info.epoch&&embeddedSize==dims,
      edgeSuppressed==suppress,embedded[embeddedRead]&&embedded[embeddedRead]->isValid());
  const bool exactUpload=sameStream&&embeddedUpload==uploads&&currentEncodedProof();
  const bool newerUpload=uploads>embeddedUpload;
  const bool freshHeldCandidate=heldEncodedProof&&sameStream&&newerUpload&&!suppress&&haveFrame&&!clearFrame&&planes[0];
  const bool currentSurface=((exactUpload&&(heldEncodedProof||geometryChanged))||freshHeldCandidate)&&
      renderer&&my_video_surface_current(renderer,info.epoch);
  const bool reproject=effect_retry::reprojectEncoded(exactUpload&&!suppress,geometryChanged,currentSurface);
  const bool resumeHeld=effect_retry::resumeHeldEncoded(heldEncodedProof,sameStream,newerUpload,
      freshHeldCandidate&&currentSurface,suppress);
  // An exact retained still may reproject without a vote. A genuinely newer
  // current upload of the same stream may use its held detector state as
  // prior evidence, just as consecutive visible frames do. A lost owner or
  // any source/representation/suppression change must discard that proof.
  if(heldEncodedProof&&!currentSurface)clearEmbedded();
  if(exactUpload&&geometryChanged&&!suppress&&!reproject){clearEmbedded();return false;}
  auto& retry=edgeRetry.select(knownAxis);
  if(embeddedReady&&!sameStream)invalidateEmbedded();
  // A previously proven exact strip may already fit again if a static
  // resize was cancelled. It is a real receipt, not a new retry budget.
  if(!geometryChanged&&embeddedReady&&embeddedUpload==uploads){if(retry.failures)retry.success();return true;}
  if(!retry.admits(uploads,staticFrame))return false;
  auto fail=[&]{
   // A paused reproject has the exact same decoder upload and a proven
   // detector read slot. Retain that small read proof only for its single
   // retry; never present it under mismatched geometry or invent another
   // detector vote. The failed write slot is not authoritative.
   const bool retain=staticFrame&&reproject&&retry.failures==0&&currentSurface&&currentEncodedProof();
   if(retain)embedded[1-embeddedRead].reset();else clearEmbedded();
   retry.fail(uploads);
   // This optional pass owns its errors, not the main video draw. An
   // uncleared error fence cannot preserve a trustworthy old read slot.
   if(!effect_retry::drainErrorBoundary([&]{return gl->glGetError();})&&retain){
    clearEmbedded();effect_retry::drainErrorBoundary([&]{return gl->glGetError();});
   }
   return false;
  };
  QA_ONLY(if(std::exchange(testFailEdge,false))return fail();)
  auto* program=programs(RenderPass::Edge);if(!program)return fail();
  auto& effect=*program;
  if(!embedded[0]||!embedded[1]){
   if(!prepareEffectAllocation(gl,"edge strip"))return fail();
   auto allocate=[&](GLenum format){
    QOpenGLFramebufferObjectFormat f;f.setInternalTextureFormat(format);
    const GLint bits=format==GL_RGB10_A2?10:8;
    for(unsigned i=0;i<embedded.size();++i){
     // A ready read strip is authoritative until the new draw succeeds,
     // including when replacing a retired spare after mixed-format resume.
     // Never overwrite that prior merely because its other slot is absent.
     if(ambient_temporal::preserveReadSlot(embeddedReady,bool(embedded[i]),i,embeddedRead))continue;
     auto& target=embedded[i];
     target=std::make_unique<QOpenGLFramebufferObject>(82,4,f);if(!target->isValid()||!target->bind())return false;
     GLint r=0,g=0,b=0;
     gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE,&r);
     gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_FRAMEBUFFER_ATTACHMENT_GREEN_SIZE,&g);
     gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_FRAMEBUFFER_ATTACHMENT_BLUE_SIZE,&b);
     if(r!=bits||g!=bits||b!=bits)return false;
     gl->glActiveTexture(GL_TEXTURE9);gl->glBindSampler(9,0);gl->glBindTexture(GL_TEXTURE_2D,target->texture());
     gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
     gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
     if(gl->glGetError()!=GL_NO_ERROR)return false;
    }
    return true;
   };
   if(edgePacked&&!allocate(GL_RGB10_A2)){
    if(reproject||resumeHeld)embedded[1-embeddedRead].reset();else clearEmbedded();
    edgePacked=false;for(int i=0;i<8&&gl->glGetError()!=GL_NO_ERROR;++i){}
   }
   if(!edgePacked&&!allocate(GL_RGBA8))return fail();
  }
  const unsigned write=1-embeddedRead;
  if(!embedded[write]->bind()||!effect.bind())return fail();
  gl->glViewport(0,0,82,4);gl->glDisable(GL_BLEND);gl->glDisable(GL_SCISSOR_TEST);gl->glDisable(GL_DITHER);gl->glColorMask(GL_TRUE,GL_TRUE,GL_TRUE,GL_TRUE);
  gl->glDisable(GL_DEPTH_TEST);gl->glDisable(GL_STENCIL_TEST);gl->glDisable(GL_CULL_FACE);
  gl->glActiveTexture(GL_TEXTURE9);gl->glBindSampler(9,0);gl->glBindTexture(GL_TEXTURE_2D,embeddedReady?embedded[embeddedRead]->texture():0);
  bindVideo(effect,gl);effect.setUniformValue(effect.u.embeddedEnabled,0);effect.setUniformValue(effect.u.embeddedPreviousValid,embeddedReady?1:0);
  effect.setUniformValue(effect.u.embeddedReproject,reproject?1:0);effect.setUniformValue(effect.u.embeddedSuppress,suppress?1:0);
  effect.setUniformValue(effect.u.externalEdgeAxis,knownAxis);effect.setUniformValue(effect.u.videoRect,rect);effect.setUniformValue(effect.u.targetPixels,QVector2D(physicalTarget.width(),physicalTarget.height()));
  gl->glUniform2i(effect.u.framePixels,info.width,info.height);
  // Prior detector evidence is independent of viewport geometry; prior
  // colors are not. New geometry or a held-to-live transition must
  // never blend the old colors across the hidden interval.
  if(geometryChanged||resumeHeld)edgeClock.invalidate();
  const bool continueHistory=embeddedReady&&edgeClock.isValid();
  const auto rates=ambient_temporal::rates(continueHistory?edgeClock.restart()/1000.:0.,continueHistory);
  if(!edgeClock.isValid())edgeClock.start();
  effect.setUniformValue(effect.u.edgeHistoryAlpha,rates.slow);
  effect.setUniformValue(effect.u.edgeHistoryFastAlpha,rates.fast);
  // The held read slot can still be RGB10 while the actual write falls
  // back to RGBA8. Allocation checked these exact attachment bits.
  const auto writeFormat=embedded[write]->format().internalTextureFormat();
  effect.setUniformValue(effect.u.edgeHistoryLevels,writeFormat==GL_RGB10_A2?1023.f:255.f);
  vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();effect.release();
  if(gl->glGetError()!=GL_NO_ERROR)return fail();
  retry.success();embeddedRead=write;embeddedReady=true;embeddedEpoch=info.epoch;embeddedUpload=uploads;embeddedSize=dims;embeddedRect=rect;edgeMode=knownAxis;edgeTarget=physicalTarget;edgeSuppressed=suppress;
  // The old retained proof has now been consumed. If the spare had to
  // fall back to another precision, do not alternate different quantizers
  // on subsequent updates. Replace only this obsolete slot next time.
  const auto& old=embedded[1-embeddedRead];
  const bool formatChanged=old&&old->format().internalTextureFormat()!=writeFormat;
  if((reproject&&formatChanged)||ambient_temporal::retireOldSpare(heldEncodedProof,reproject,resumeHeld,formatChanged))embedded[1-embeddedRead].reset();
  if(resumeHeld)heldEncodedProof=false;
  return true;
 }
 GLuint embeddedTexture()const{return embeddedReady&&embedded[embeddedRead]?embedded[embeddedRead]->texture():0;}

 bool resetHistory=false, clearFrame=false, haveFrame=false, importBusy=false, subtitleBusy=false, historySampled=false;
 bool compactPacked=true;

 bool historyReady=false,historyFailureReported=false;
 quint64 historyUpload=0,historyEpoch=0;
#ifdef MYVID_QA
 // Count successful native uploads even when a later draw is superseded
 // before a Qt swap. Bytes exclude pitch, failed attempts and driver work.
 quint64 cpuUploads=0,cpuVisibleBytes=0,cpuPlaneUploads=0,cudaCopies=0,vaapiImports=0,cudaVisibleBytes=0;
 quint64 planeAllocations=0,peakPlaneBytes=0,peakDrawEffectBytes=0;
 void recordUpload(){
  if(info.software){
   ++cpuUploads;
   // One successful glTexSubImage2D per active plane (RGBA, Y/UV or Y/U/V).
   cpuPlaneUploads+=1+info.layout;
   cpuVisibleBytes+=video_memory::planes(info.width,info.height,info.layout,info.ten_bit,false);
  }
  else if(info.dma_buf)++vaapiImports;
  else{
   ++cudaCopies;
   cudaVisibleBytes+=video_memory::planes(info.width,info.height,info.layout,info.ten_bit,false);
  }
 }
#endif
 QA_ONLY(quint64 historyUpdates=0,historyCells=0,prefilterCells=0;)
 QSize compactGrid;QRect compactCrop;QRegion historyCoverage;
 std::array<QRect,4> popupRegions{};QRect tooltipRegion,osdRegion; int strip=0; bool ambient=true;
 NativeFrameInfo info{};
 quint64 uploads=0;
 QA_ONLY(MeasuredStage prepareCost,uploadCost;
 const bool profileMemory=qEnvironmentVariableIntValue("MYVID_HW_MEMORY_PROFILE")==1;)
 GLuint planes[3]{}, subtitleTexture=0; unsigned subtitleWidth=0,subtitleHeight=0; uint64_t subtitleId=0; QVector4D subtitleRect;
 subtitle_upload::Admission subtitleAttempt;
 void bindVideo(VideoProgram& shader,QOpenGLExtraFunctions* gl){
  if(!info.layout){
   gl->glActiveTexture(GL_TEXTURE0);gl->glBindTexture(GL_TEXTURE_2D,planes[0]);
  }else{
   for(unsigned i=0;i<=info.layout;i++){gl->glActiveTexture(GL_TEXTURE0+i);gl->glBindTexture(GL_TEXTURE_2D,planes[i]);}
   const auto kr=info.kr,kb=info.kb,kg=1.f-kr-kb;
   const float m[]={1,0,2*(1-kr),1,-2*kb*(1-kb)/kg,-2*kr*(1-kr)/kg,1,2*(1-kb),0};
   shader.setUniformValue(shader.u.yuvMatrix,QMatrix3x3(m));
   const float storage=info.ten_bit?65535.f:255.f;
   const float packedUnit=float(1u<<info.shift);
   const float codeUnit=(info.ten_bit?4.f:1.f)*packedUnit;
   const float full=storage/((info.ten_bit?1023.f:255.f)*packedUnit);
   shader.setUniformValue(shader.u.yuvOffset,QVector3D(info.full_range?0:16.f*codeUnit/storage,128.f*codeUnit/storage,128.f*codeUnit/storage));
   shader.setUniformValue(shader.u.yuvScale,info.full_range?QVector3D(full,full,full):
       QVector3D(storage/(219.f*codeUnit),storage/(224.f*codeUnit),storage/(224.f*codeUnit)));
  }
  shader.setUniformValue(shader.u.pixelLayout,int(info.layout));
  shader.setUniformValue(shader.u.sourceTenBit,int(info.ten_bit!=0));
 }
 void discardPlanes(QOpenGLExtraFunctions* gl){
  // Retire exact native registrations/import pins before deleting GL names.
  my_video_release_textures(renderer);
  if(planes[0]||planes[1]||planes[2])gl->glDeleteTextures(3,planes);
  planes[0]=planes[1]=planes[2]=0;
 }
 bool preparePlanes(QOpenGLExtraFunctions* gl,const NativeFrameInfo& next){
  if(next.layout>2||!next.width||!next.height)return false;
  const bool complete=planes[0]&&(!next.layout||planes[1])&&(next.layout<2||planes[2]);
  if(complete&&next.width==info.width&&next.height==info.height&&next.ten_bit==info.ten_bit&&next.layout==info.layout&&next.dma_buf==info.dma_buf)return true;
  discardPlanes(gl);
  // paintGL owns this context. A failed GL operation is not a valid
  // allocation receipt: never publish a subset of the new texture names.
  if(gl->glGetError()!=GL_NO_ERROR)return false;
  GLint maximum=0,unpackBuffer=0,boundTexture=0;
  gl->glGetIntegerv(GL_MAX_TEXTURE_SIZE,&maximum);
  gl->glGetIntegerv(GL_PIXEL_UNPACK_BUFFER_BINDING,&unpackBuffer);
  gl->glGetIntegerv(GL_TEXTURE_BINDING_2D,&boundTexture);
  if(gl->glGetError()!=GL_NO_ERROR||maximum<=0||next.width>unsigned(maximum)||next.height>unsigned(maximum))return false;
  GLuint fresh[3]{};
  gl->glGenTextures(next.layout+1,fresh);
  bool okay=gl->glGetError()==GL_NO_ERROR&&fresh[0]&&(!next.layout||fresh[1])&&(next.layout<2||fresh[2]);
  gl->glBindBuffer(GL_PIXEL_UNPACK_BUFFER,0);
  if(gl->glGetError()!=GL_NO_ERROR)okay=false;
  QA_ONLY(uint64_t bytes=0;)
  for(unsigned i=0;okay&&i<=next.layout;i++){
   const bool rgb=!next.layout;
   const bool paired=next.layout==1&&i==1;
   const int width=i?(next.width+1)/2:next.width,height=i?(next.height+1)/2:next.height;
   gl->glBindTexture(GL_TEXTURE_2D,fresh[i]);
   if(gl->glGetError()!=GL_NO_ERROR){okay=false;break;}
   if(!next.dma_buf)gl->glTexImage2D(GL_TEXTURE_2D,0,rgb?GL_RGBA8:paired?(next.ten_bit?GL_RG16:GL_RG8):(next.ten_bit?GL_R16:GL_R8),
       width,height,0,rgb?GL_RGBA:paired?GL_RG:GL_RED,next.ten_bit?GL_UNSIGNED_SHORT:GL_UNSIGNED_BYTE,nullptr);
   if(gl->glGetError()!=GL_NO_ERROR){okay=false;break;}
   gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
   gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
   gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);
   gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
   okay=gl->glGetError()==GL_NO_ERROR;
   QA_ONLY(if(!next.dma_buf)bytes+=uint64_t(width)*height*(rgb?4:paired?2:1)*(next.ten_bit?2:1);)
  }
  gl->glBindBuffer(GL_PIXEL_UNPACK_BUFFER,GLuint(unpackBuffer));
  gl->glBindTexture(GL_TEXTURE_2D,GLuint(boundTexture));
  if(gl->glGetError()!=GL_NO_ERROR)okay=false;
  if(!okay){gl->glDeleteTextures(3,fresh);return false;}
  for(unsigned i=0;i<3;i++)planes[i]=fresh[i];
  QA_ONLY(++planeAllocations;peakPlaneBytes=qMax(peakPlaneBytes,quint64(bytes));)
  QA_ONLY(if(profileMemory)fprintf(stderr,"MYVID_MEMORY video_texture_nominal=%llu width=%u height=%u layout=%u bit_depth=%u cpu_upload=%u\n",
      static_cast<unsigned long long>(bytes),next.width,next.height,next.layout,next.ten_bit?10u:8u,next.software);)
  return true;
 }
 void clearSubtitle(QOpenGLExtraFunctions* gl,bool pressure){
  subtitleId=0;subtitleRect={};
  if(pressure)subtitleAttempt.reset();
  constexpr uint64_t reuseBudget=256*1024;
  if(subtitleTexture&&(pressure||4ull*subtitleWidth*subtitleHeight>reuseBudget)){
   gl->glDeleteTextures(1,&subtitleTexture);subtitleTexture=0;subtitleWidth=subtitleHeight=0;
  }
 }
 void uploadSubtitle(QOpenGLExtraFunctions* gl,const NativeSubtitleInfo& next){
  // A newly observed cue supersedes the displayed receipt immediately.
  // The old valid allocation may still be reused, but never displayed
  // under the new cue id unless the exact upload and state restore succeed.
  subtitleId=0;subtitleRect={};
  if(!subtitle_upload::validCue(next.id,next.rgba,next.width,next.height,next.x,next.y,next.w,next.h)){
   clearSubtitle(gl,false);subtitleAttempt.finish();return;
  }
  const auto result=subtitle_upload::upload(gl,subtitleTexture,subtitleWidth,subtitleHeight,next.width,next.height,next.rgba);
  if(result!=subtitle_upload::Result::Committed){
   clearSubtitle(gl,false);
   if(result==subtitle_upload::Result::Unsupported)subtitleAttempt.finish();
   else subtitleAttempt.fail(uploads);
   return;
  }
  subtitleId=next.id;subtitleRect=QVector4D(next.x,next.y,next.w,next.h);subtitleAttempt.finish();
 }
 bool updateTextures(QOpenGLExtraFunctions* gl QA_ONLY(,bool profile)){
  importBusy=false;subtitleBusy=false;historySampled=false;
  const bool clearing=std::exchange(clearFrame,false);
  if(clearing){haveFrame=false;resetHistory=true;clearSubtitle(gl,false);subtitleAttempt.reset();}
  bool advanced=false;
  NativeFrameInfo next{};
  int prepared=0;
  if(renderer){
   QA_ONLY(MeasureStage measure(profile?&prepareCost:nullptr);)
   prepared=my_video_next(renderer,&next);
  }
  if(prepared==-2){importBusy=true;return false;}
  if(prepared==-3){haveFrame=false;resetHistory=true;importBusy=true;return false;}
  if(prepared>0&&next.width&&next.height){
   QA_ONLY(MeasureStage measure(profile?&uploadCost:nullptr);)
   const bool newEpoch=next.epoch!=info.epoch;
   const auto oldInfo=info;
   if(newEpoch){resetEffectAdmission();clearSubtitle(gl,false);subtitleAttempt.reset();}
   // Keep the existing native plane allocation/registration for seeks
   // on the same live decoder. Only the small visual history is reset.
   const bool allocated=preparePlanes(gl,next);info=next;
   int status=allocated?my_video_upload(renderer,planes[0],planes[1],planes[2]):my_video_upload(renderer,0,0,0);
   if(next.dma_buf&&status==1){
    NativeFrameInfo fallback{};
    if(my_video_next(renderer,&fallback)==1&&!fallback.dma_buf&&fallback.epoch==next.epoch){
     const bool allocatedFallback=preparePlanes(gl,fallback);info=fallback;
     status=allocatedFallback?my_video_upload(renderer,planes[0],planes[1],planes[2]):my_video_upload(renderer,0,0,0);
    }
   }
   haveFrame=status==0;
   if(!haveFrame)discardPlanes(gl);
   if(haveFrame){
    ++uploads;QA_ONLY(recordUpload();)
    // Reduced storage carries native normalized components. Never blend
    // across a changed raster, layout, code packing or color transform.
    const bool representationChanged=info.width!=oldInfo.width||info.height!=oldInfo.height||
        info.layout!=oldInfo.layout||info.ten_bit!=oldInfo.ten_bit||info.shift!=oldInfo.shift||
        info.full_range!=oldInfo.full_range||info.kr!=oldInfo.kr||info.kb!=oldInfo.kb;
    if(representationChanged)resetEffectAdmission();
   }
   advanced=haveFrame;
  }
  NativeSubtitleInfo nextSubtitle{};
  const int subtitleStatus=renderer&&!clearing?my_video_subtitle(renderer,&nextSubtitle):0;
  subtitleBusy=subtitleStatus==-2;
  // Lock contention has the existing bounded retry; a superseded authored
  // viewport (-3) instead waits for the actor's existing readiness wake.
  // Neither revokes already displayed same-cue pixels. Epoch boundaries
  // above explicitly retire old cues, and blank video never uploads them.
  if(haveFrame&&!subtitleBusy&&subtitleStatus!=-3){
   if(!nextSubtitle.id){
    if(subtitleId||subtitleAttempt.seen()){clearSubtitle(gl,false);subtitleAttempt.reset();}
   }else if(nextSubtitle.id!=subtitleId&&subtitleAttempt.admits(nextSubtitle.id,uploads)){
    uploadSubtitle(gl,nextSubtitle);
   }
  }
  return advanced;
 }
 bool suspendVisual(QOpenGLExtraFunctions* gl){
  const bool parked=renderer&&my_video_suspend(renderer);
  // A completed synchronous upload discards its decoder-frame pin.
  // Until another native frame exists the current texture may be the
  // only exact still. Retain it, never clone its data or force a seek.
  const bool keep=haveFrame&&renderer&&!parked&&my_video_surface_current(renderer,info.epoch);
  if(renderer&&(!keep||!info.dma_buf))my_video_release_textures(renderer);
  if(!keep){
   if(planes[0])gl->glDeleteTextures(3,planes);
   planes[0]=planes[1]=planes[2]=0;haveFrame=false;
  }
  clearSubtitle(gl,true);clearReduced();resetHistory=true;
  // Without a parked replacement, the exact last video texture is retained.
  // Its encoded-border proof also cannot be recreated from a single paused
  // frame. Keep just the latest 82x4 strip (1312 nominal bytes); discard the
  // spare, all other effects, and the elapsed hidden temporal interval.
  if(keep&&currentEncodedProof()){
   embedded[1-embeddedRead].reset();heldEncodedProof=true;edgeClock.invalidate();
  }else clearEmbedded();
  // Actual visibility retirement is a new allocation opportunity. The
  // next exposure (including a retained paused still) gets one bounded
  // attempt per demanded effect; no timer, per-paint or resize retry.
  edgeRetry.reset();compactRetry.reset();
  return keep;
 }
 void reclaimBlank(QOpenGLExtraFunctions* gl){
  if(haveFrame||importBusy)return;
  clearSubtitle(gl,true);clearEffects();
  if(renderer&&retireBlankPlanes(haveFrame,importBusy,info.dma_buf,
       my_video_surface_current(renderer,info.epoch),planes[0]!=0)){
   // Do not drop a pending decoder frame/CPU fallback or a live DMA-BUF
   // import. Release only the obsolete texture registration and GL planes.
   my_video_release_textures(renderer);
   gl->glDeleteTextures(3,planes);planes[0]=planes[1]=planes[2]=0;
  }
 }
 void reclaimIdle(QOpenGLExtraFunctions* gl){
  if(renderer){my_video_release_textures(renderer);my_video_reclaim_idle(renderer);}
  if(planes[0])gl->glDeleteTextures(3,planes);
  planes[0]=planes[1]=planes[2]=0;
  clearSubtitle(gl,true);clearEffects();haveFrame=false;
 }
 void cleanup(QOpenGLExtraFunctions* gl){
  reclaimIdle(gl);resetEffectAdmission();compactPacked=true;edgePacked=true;compactErrors.resetContext();
  if(renderer){my_video_renderer_drop(renderer);renderer=nullptr;}
 }
 bool usableHistory()const{return historyReady&&history&&history->isValid()&&prefilter&&prefilter->isValid()&&historyEpoch==info.epoch&&!resetHistory;}
 void clearReduced(){
  history.reset();prefilter.reset();historyReady=false;historyEpoch=0;historyUpload=0;
  compactGrid={};compactCrop={};historyCoverage=QRegion();geometryCache.clear();
 }
 void clearEffects(){clearEmbedded();clearReduced();resetHistory=false;}
 quint64 effectBytes()const{return history&&prefilter?compact_effects::nominalBytes(compactCrop.size()):0;}
 quint64 embeddedBytesLive()const{
  quint64 bytes=0;for(const auto& f:embedded)if(f)bytes+=quint64(f->width())*f->height()*4u;
  return bytes;
 }
 quint64 totalEffectBytes()const{return effectBytes()+embeddedBytesLive();}
 void compactUniforms(VideoProgram& effect,QOpenGLExtraFunctions* gl,RenderPass pass)const{
  effect.setUniformValue(effect.u.compactMode,1);effect.setUniformValue(effect.u.compactPacked,compactPacked?1:0);
  gl->glUniform2i(effect.u.compactGrid,compactGrid.width(),compactGrid.height());
  gl->glUniform2i(effect.u.compactOrigin,compactCrop.x(),compactCrop.y());
  gl->glUniform2i(effect.u.compactSize,compactCrop.width(),compactCrop.height());
  if(pass==RenderPass::Reduce)return; // raw compact scene only
  gl->glUniform2i(effect.u.framePixels,info.width,info.height);
  if(pass==RenderPass::Prefilter){
   gl->glUniform2i(effect.u.prefilterPixels,compactGrid.width()*2,compactGrid.height()*2);
   return;
  }
  effect.setUniformValue(effect.u.backdropTexel,QVector2D(1.f/compactGrid.width(),1.f/compactGrid.height()));
 }
 using CompactGeometry=compact_effects::Geometry;
 compact_effects::GeometryCache geometryCache;
 CompactGeometry compactGeometry(bool embeddedCandidate,const QRectF& fitted,QSize viewport,QSize physicalFit){
  return geometryCache.resolve({QSize(info.width,info.height),physicalFit,fitted,viewport,
      popupRegions,tooltipRegion,osdRegion,strip,embeddedCandidate});
 }
 template<class Programs,class StaticRetry>
 bool updateHistory(QOpenGLExtraFunctions* gl,Programs&& programs,QOpenGLVertexArrayObject& vao,bool advanced,bool overlayVisible,bool embeddedCandidate,bool staticFrame,const QRectF& fitted,QSize viewport,QSize physicalFit,StaticRetry&& staticRetry){
  auto readError=[&]{return gl->glGetError();};
  if(!compactErrors.beforeEffects(overlayVisible||embeddedCandidate,readError))return false;
  const bool geometryReady=overlayVisible&&!fitted.isEmpty();
  if(!compactRetry.admits(geometryReady,uploads,staticFrame)){
   // Clipped/invalid geometry may retire physical storage without
   // releasing its logical owner or renewing that owner's retry budget.
   if((!compactRetry.demanded()||!geometryReady)&&(history||prefilter))clearReduced();
   return true;
  }
  const auto geometry=compactGeometry(embeddedCandidate,fitted,viewport,physicalFit);
  const auto& grid=geometry.grid;const auto& coverage=geometry.coverage;const auto& crop=geometry.crop;
  if(crop.isEmpty()){clearReduced();return true;}
  const bool changed=grid!=compactGrid||crop!=compactCrop||coverage!=historyCoverage;
  const bool fresh=!history||!prefilter||history->size()!=crop.size();
  const bool reset=std::exchange(resetHistory,false);
  const bool validate=reset||changed||fresh||!historyReady||historyEpoch!=info.epoch;
  if(!advanced&&!validate&&historyUpload==uploads)return true;
  compactGrid=grid;compactCrop=crop;historyCoverage=coverage;
  historyReady=false;historyEpoch=0;
  auto unavailable=[&](const char* reason){
   if(!historyFailureReported){qWarning()<<"MyVid: compact effects unavailable; direct ambient/tint fallback:"<<reason;historyFailureReported=true;}
   clearReduced();compactRetry.fail(uploads);
   const bool edgeSafe=compactErrors.afterFailure(readError);
   // A single paused overlay failure owns exactly this logical crop and
   // current native frame. No retained texture or history can be reused.
   if(edgeSafe&&staticFrame)staticRetry(geometry,fitted,viewport,physicalFit,embeddedCandidate);
   return edgeSafe;
  };
  auto* sceneProgram=programs(RenderPass::Prefilter);if(!sceneProgram){return unavailable("scene shader");}
  auto* resultProgram=programs(RenderPass::Reduce);if(!resultProgram){return unavailable("result shader");}
  auto& sceneEffect=*sceneProgram;auto& resultEffect=*resultProgram;
  auto bind=[&](int unit,GLuint texture){gl->glActiveTexture(GL_TEXTURE0+unit);gl->glBindSampler(unit,0);gl->glBindTexture(GL_TEXTURE_2D,texture);};
  auto configure=[&](std::unique_ptr<QOpenGLFramebufferObject>& f,QSize size,GLenum format){
   QOpenGLFramebufferObjectFormat fmt;fmt.setInternalTextureFormat(format);
   f=std::make_unique<QOpenGLFramebufferObject>(size,fmt);
   if(!f->isValid()||!f->bind())return false;
   GLint red=0,green=0,blue=0;
   gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE,&red);
   gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_FRAMEBUFFER_ATTACHMENT_GREEN_SIZE,&green);
   gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_FRAMEBUFFER_ATTACHMENT_BLUE_SIZE,&blue);
   const int bits=format==GL_RGB10_A2?10:8;
   if(red!=bits||green!=bits||blue!=bits)return false;
   bind(7,f->texture());gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
   gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
   gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);
   gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
   return gl->glGetError()==GL_NO_ERROR;
  };
  if(fresh){
   if(!prepareEffectAllocation(gl,"compact backdrop")){return unavailable("prior GL error queue");}
   history.reset();prefilter.reset();
   QSize scene(crop.width()*2,crop.height()*2);
   if(compactPacked&&(!configure(prefilter,scene,GL_RGB10_A2)||!configure(history,crop.size(),GL_RGB10_A2))){
    history.reset();prefilter.reset();compactPacked=false;for(int i=0;i<8&&gl->glGetError()!=GL_NO_ERROR;++i){}
   }
   if(!compactPacked&&(!configure(prefilter,scene,GL_RGBA8)||!configure(history,crop.size(),GL_RGBA8))){return unavailable("4-byte framebuffers");}
   if(!history||!prefilter){return unavailable("framebuffer allocation");}
  }
  auto states=[&]{gl->glDisable(GL_BLEND);gl->glDisable(GL_SCISSOR_TEST);gl->glDisable(GL_DITHER);
   gl->glDisable(GL_DEPTH_TEST);gl->glDisable(GL_STENCIL_TEST);gl->glDisable(GL_CULL_FACE);gl->glColorMask(GL_TRUE,GL_TRUE,GL_TRUE,GL_TRUE);};
  auto drawRegions=[&](int factor){
   vao.bind();
   // A single region equals its bounding crop, already the full viewport.
   if(coverage.rectCount()==1){gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();return;}
   gl->glEnable(GL_SCISSOR_TEST);
   for(const auto& r:coverage){auto local=r.translated(-crop.topLeft());gl->glScissor(local.x()*factor,local.y()*factor,local.width()*factor,local.height()*factor);gl->glDrawArrays(GL_TRIANGLES,0,3);}
   gl->glDisable(GL_SCISSOR_TEST);vao.release();
  };
  if(!prefilter->bind()||!sceneEffect.bind()){return unavailable("scene bind");}
  states();gl->glViewport(0,0,crop.width()*2,crop.height()*2);
  // No texture may sample the attachment it currently writes.
  bind(7,0);bind(3,0);bindVideo(sceneEffect,gl);compactUniforms(sceneEffect,gl,RenderPass::Prefilter);
  sceneEffect.setUniformValue(sceneEffect.u.embeddedEnabled,0);
  drawRegions(2);sceneEffect.release();
  if(validate&&gl->glGetError()!=GL_NO_ERROR){return unavailable("scene draw");}
  if(!history->bind()||!resultEffect.bind()){return unavailable("result bind");}
  // The preceding pass leaves blending and scissoring disabled. The
  // reduction reads only the prefiltered components on unit 7. Source
  // planes and the YUV transform are needed again at presentation.
  gl->glViewport(0,0,crop.width(),crop.height());bind(7,prefilter->texture());
  compactUniforms(resultEffect,gl,RenderPass::Reduce);
  drawRegions(1);resultEffect.release();
  // Even a steady advanced frame owns the compact draw's result.
  // Never publish stale history or carry its GL error into the edge pass.
  const auto boundary=effect_retry::finishCompactDraw(readError,[&]{return unavailable("result draw");});
  if(!boundary.committed)return boundary.edgeSafe;
  historySampled=info.dma_buf!=0;compactRetry.success();historyReady=true;historyFailureReported=false;historyEpoch=info.epoch;
  historyUpload=uploads;
  QA_ONLY(++historyUpdates;
  quint64 cells=0;for(const auto& r:coverage)cells+=quint64(r.width())*r.height();historyCells+=cells;prefilterCells+=cells*4;)
  return true;
 }

};
class Video:public QOpenGLWidget{
 void* player; NativeSurface renderer;
 QTimer videoTick,idleReclaim,importRetry; QSocketNotifier* displayEvents=nullptr;
 QElapsedTimer seekFrameDeadline;
 effect_retry::SeekResume seekEffectResume;
 bool playDemand=false,seekDemand=false,paintPosted=false,retired=false,noVideo=false;
 bool surfaceExposed=true,demandVisible=false,hiddenReleasePending=false,hiddenStillRetained=false,restoringHidden=false;
 uint64_t lostStillEpoch=0;double lostStillPts=0;
 unsigned subtitleRetries=0;
 idle_reclaim::Gate idleGate;
 QA_ONLY(unsigned hiddenReclaims=0,idleReclaims=0;)
 double pendingSwapPts=0,lastSwapPts=0;
 uint64_t lastSwapEpoch=0;
 QA_ONLY(uint64_t rejectedSeekSwaps=0;)
#ifdef MYVID_QA
 // This describes only the successfully uploaded decoder-to-GL route.
 // A Qt frameSwapped signal is not proof of Wayland direct scanout.
 enum class UploadRoute { Cpu, CudaCopy, VaapiImport };
 UploadRoute pendingSwapRoute=UploadRoute::Cpu;
 uint64_t cpuUploadSwaps=0,cudaCopySwaps=0,vaapiDmaSwaps=0;
 qint64 lastSwapSteadyNs=0;
#endif
 GLuint lastReportedFbo=0; QSize lastReportedTarget,subtitleViewport; float outputQuantization=1.f/255.f;
 QA_ONLY(int lastReportedTargetBits=0,lastReportedTargetSamples=0;uint64_t lastReportedTargetBytes=0;)
 std::unique_ptr<VideoProgram> presentation,adjustedPresentation;
 EffectProgram edgeProgram,prefilterProgram,reduceProgram;
#ifdef MYVID_QA
 unsigned testFailEdgeFactory=0;
 unsigned testEdgeFactoryAttempts=0,testStaticRetryPermits=0;
 unsigned testFailCompactFactory=0,testCompactFactoryAttempts=0,testCompactPermitCount=0;
#endif
 VideoProgram* effectProgram(RenderPass pass){
  auto factory=[this,pass]{return fusedProgram(context(),true,pass);};
  switch(pass){
   case RenderPass::Edge:
#ifdef MYVID_QA
    // Test-only: retire a previously valid slot with its GL context current,
    // so the next admitted factory call can fail at the real cache boundary.
    if(testFailEdgeFactory)edgeProgram.reset();
    return edgeProgram.ensure([this,&factory]() -> std::unique_ptr<VideoProgram>{
     if(qEnvironmentVariable("MYVID_ISOLATED_TEST")=="1")++testEdgeFactoryAttempts;
     if(testFailEdgeFactory){--testFailEdgeFactory;return {};}
     return factory();
    });
#else
    return edgeProgram.ensure(factory);
#endif
   case RenderPass::Prefilter:
#ifdef MYVID_QA
    // Explicit isolated fixture only; the real program cache/failure
    // path is exercised before any compact history allocation.
    if(testFailCompactFactory)prefilterProgram.reset();
    return prefilterProgram.ensure([this,&factory]() -> std::unique_ptr<VideoProgram>{
     if(qEnvironmentVariable("MYVID_ISOLATED_TEST")=="1")++testCompactFactoryAttempts;
     if(testFailCompactFactory){--testFailCompactFactory;return {};}
     return factory();
    });
#else
    return prefilterProgram.ensure(factory);
#endif
   case RenderPass::Reduce:return reduceProgram.ensure(factory);
   default:return nullptr;
  }
 }
 bool presentationNeutral=false,adjustedAttempted=false,adjustmentsDirty=true;
 int activeAdjustments=0;
 QOpenGLVertexArrayObject presentationVao; QHash<QByteArray,int> adjustments;
 QMetaObject::Connection aboutToDestroy;
 uint64_t pendingSwapEpoch=0,pendingSwapUpload=0;
 bool everPainted=false;
 QA_ONLY(uint64_t uniquePaints=0,uniqueSwaps=0,hardwareSurfacePaints=0; qint64 firstPaintNs=0,uniqueSwapGapNs=0,lastUniqueSwapNs=0;)
 presentation_receipt::Gate drawReceipt;
#ifdef MYVID_QA
 // Fault injection is armed only by the explicit private --self-test
 // entry, never by an environment flag on ordinary playback.
 bool testDrawArmed=false,testDrawFailed=false,testDrawRetry=false,testDrawRecovered=false,testDrawCleared=false;
 uint64_t testDrawUpload=0,testDrawEpoch=0;
 const bool profile=qEnvironmentVariableIsSet("MYVID_PERF_TEST");
 const bool testBlankStorage=qEnvironmentVariableIntValue("MYVID_BLANK_STORAGE_TEST")==1&&qEnvironmentVariableIntValue("MYVID_ISOLATED_TEST")==1;
 quint64 testBlankPaintCount=0;
 MeasuredStage paintCost,swapCadence;
 std::chrono::steady_clock::time_point lastSwap{}; quint64 swaps=0;
#endif
 bool canDemand()const{return !retired&&surfaceExposed&&isVisible()&&window()&&!window()->isMinimized();}
 bool nativePending()const{return renderer.renderer&&my_video_pending(renderer.renderer);}
 void clearPendingSwap(){pendingSwapEpoch=0;pendingSwapUpload=0;pendingSwapPts=0;QA_ONLY(pendingSwapRoute=UploadRoute::Cpu;)}
 void retirePresentationReceipt(){clearPendingSwap();drawReceipt.reset();}
 void requestPaint(){
  if(!canDemand()||paintPosted)return;
  paintPosted=true;
  // Qt is allowed to merge update() made inside the paint currently being
  // composed. Carry a positive queue demand past that native paint instead.
  QTimer::singleShot(0,this,[this]{paintPosted=false;if(canDemand())update();});
 }
 void refreshWatchdog(){
  if(!canDemand()||(!playDemand&&!seekDemand)){videoTick.stop();return;}
  const int interval=displayEvents?(seekDemand?16:40):4;
  if(!videoTick.isActive()||videoTick.interval()!=interval)videoTick.start(interval);
 }
 void publishSubtitleViewport(){
  if(!canDemand())return;
  const QSize target(qRound(width()*devicePixelRatioF()),qRound(height()*devicePixelRatioF()));
  if(target.isEmpty()||target==subtitleViewport)return;
  subtitleViewport=target;
  // The actor fits the source display aspect inside these physical pixels,
  // retaining original libass storage size. No GL query or decode needed.
  my_video_subtitle_viewport(player,unsigned(target.width()),unsigned(target.height()));
 }
 void reportVideoTarget(QOpenGLExtraFunctions* gl,GLuint fbo,QSize target){
  if(!fbo||target.isEmpty()||(fbo==lastReportedFbo&&target==lastReportedTarget))return;
  lastReportedFbo=fbo;lastReportedTarget=target;
  const GLenum channels[]={GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE,GL_FRAMEBUFFER_ATTACHMENT_GREEN_SIZE,
      GL_FRAMEBUFFER_ATTACHMENT_BLUE_SIZE,GL_FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE};
  GLint colorBits=0;
  QA_ONLY(GLint bits=0,samples=0;)
  for(int i=0;i<3 QA_ONLY(+1);i++){
   GLint value=0;gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,channels[i],&value);
   QA_ONLY(bits+=value;)
   if(i<3&&value>0)colorBits=colorBits?qMin(colorBits,value):value;
  }
  outputQuantization=1.f/float((1u<<qBound(8,colorBits,10))-1u);
#ifdef MYVID_QA
  gl->glGetIntegerv(GL_SAMPLES,&samples);
  lastReportedTargetBits=qMax(0,bits);lastReportedTargetSamples=qMax(0,samples);
  lastReportedTargetBytes=video_memory::image(target.width(),target.height(),(lastReportedTargetBits+7)/8,qMax(1,lastReportedTargetSamples));
  if(!renderer.profileMemory)return;
  // Only this observed attachment. Qt/Wayland swapchain, resolves, padding
  // and compositor and driver allocations are not inferred from this number.
  if(bits>0)fprintf(stderr,"MYVID_MEMORY qt_color_target_nominal=%llu width=%d height=%d color_bits=%d samples=%d\n",
      static_cast<unsigned long long>(lastReportedTargetBytes),
      target.width(),target.height(),bits,samples);
#endif
 }
 void releaseHiddenVisual(){
  if(!context()||!renderer.renderer){hiddenReleasePending=false;return;}
  makeCurrent();
  if(QOpenGLContext::currentContext()!=context()){hiddenReleasePending=true;return;}
  hiddenStillRetained=renderer.suspendVisual(context()->extraFunctions());
  hiddenReleasePending=false;restoringHidden=true;QA_ONLY(++hiddenReclaims;)
  doneCurrent();
 }
 // Only a failed optional edge pass on a genuinely static exposure
 // schedules a callback. Exact media/upload and failure-ticket ownership
 // is rechecked on delivery; no active-frame retry cadence or idle poll.
 void queueStaticEdgeRetry(){
  if(playDemand||seekDemand||noVideo||retired||!canDemand()||!renderer.ambient||!renderer.renderer||!renderer.haveFrame||renderer.clearFrame)return;
  auto* gate=&renderer.edgeRetry.current();const uint64_t epoch=renderer.info.epoch,upload=renderer.uploads;
  const auto ticket=gate->queueStatic(upload);if(!ticket)return;
  QTimer::singleShot(32,this,[this,gate,epoch,upload,ticket]{
   if(playDemand||seekDemand||noVideo||retired||!canDemand()||!renderer.ambient||!renderer.renderer||!renderer.haveFrame||renderer.clearFrame||
      &renderer.edgeRetry.current()!=gate||renderer.info.epoch!=epoch||renderer.uploads!=upload||!my_video_surface_current(renderer.renderer,epoch)){
    gate->cancelStatic(ticket);return;
   }
   if(gate->permitStatic(ticket,upload)){QA_ONLY(if(qEnvironmentVariable("MYVID_ISOLATED_TEST")=="1")++testStaticRetryPermits;)requestPaint();}
  });
 }
 void queueStaticCompactRetry(const NativeSurface::CompactGeometry& geometry,QRectF fitted,QSize viewport,QSize physicalFit,bool embeddedCandidate){
  if(playDemand||seekDemand||noVideo||retired||!canDemand()||!renderer.renderer||!renderer.haveFrame||renderer.clearFrame)return;
  const uint64_t epoch=renderer.info.epoch,upload=renderer.uploads;
  const auto owners=renderer.compactRetry.ownerMask();const auto ticket=renderer.compactRetry.queueStatic(upload);if(!ticket)return;
  const qreal dpr=devicePixelRatioF();
  QTimer::singleShot(32,this,[this,geometry,fitted,viewport,physicalFit,embeddedCandidate,epoch,upload,owners,ticket,dpr]{
   auto& gate=renderer.compactRetry;
   if(!gate.staticPending(ticket,upload))return;
   if(playDemand||seekDemand||noVideo||retired||!canDemand()||!renderer.renderer||!renderer.haveFrame||renderer.clearFrame||
      renderer.info.epoch!=epoch||renderer.uploads!=upload||gate.ownerMask()!=owners||renderer.ambient!=embeddedCandidate||
      size()!=viewport||devicePixelRatioF()!=dpr||!my_video_surface_current(renderer.renderer,epoch)){
    gate.cancelStatic(ticket);return;
   }
   const auto current=renderer.compactGeometry(embeddedCandidate,fitted,viewport,physicalFit);
   if(current.grid!=geometry.grid||current.coverage!=geometry.coverage||current.crop!=geometry.crop){gate.cancelStatic(ticket);return;}
   if(gate.permitStatic(ticket,upload)){QA_ONLY(if(qEnvironmentVariable("MYVID_ISOLATED_TEST")=="1")++testCompactPermitCount;)requestPaint();}
  });
 }
 void readmitIdleReclaim(){
  // Only existing snapshot, exposure and display readiness/swap events
  // can re-admit a deferred obligation. If none arrives later there is no
  // time-bounded guarantee; never revive the idle polling timer. No new
  // native queries or GL work during playing/paused/EOF.
  if(!idleGate.deferred||!noVideo||retired||!canDemand()||!context()||
     idleReclaim.isActive()||!hasVisualPlanes())return;
  if(idleGate.admit(noVideo,true,true,nativePending(),my_video_idle_current(player)))
   idleReclaim.start(0);
 }
 void applyAvailability(bool visible){
  if(demandVisible==visible)return;
  demandVisible=visible;subtitleRetries=0;
  if(!visible){
   renderer.edgeRetry.retireStatic();renderer.compactRetry.retireStatic();seekEffectResume.clear();
   my_video_expect(player,false);retirePresentationReceipt();videoTick.stop();importRetry.stop();idleReclaim.stop();
   if(noVideo)idleGate.defer();
   if(displayEvents)displayEvents->setEnabled(false);
   releaseHiddenVisual();
  }else{
   if(hiddenReleasePending)releaseHiddenVisual();
   hiddenStillRetained=false;
   publishSubtitleViewport();
   my_video_expect(player,true);
   if(displayEvents){my_display_drain(player);displayEvents->setEnabled(true);}
   requestPaint();refreshWatchdog();readmitIdleReclaim();
  }
 }
 void releaseGl(){
  // A destroyed GL backing target cannot earn a later composition swap
  // receipt, even if the replacement context presents the same epoch.
  retirePresentationReceipt();
  seekEffectResume.clear();
  videoTick.stop();importRetry.stop();subtitleRetries=0;
  lastReportedFbo=0;lastReportedTarget={};QA_ONLY(lastReportedTargetBits=0;lastReportedTargetSamples=0;lastReportedTargetBytes=0;)
  if(!context()||(!renderer.renderer&&!presentation))return;
  // A genuinely lost GL context is different from choosing to reclaim a
  // live texture. If no replacement exists, remember the media point for
  // a guarded exact recovery when a new context can present it.
  if(!retired&&!demandVisible&&renderer.haveFrame&&renderer.renderer&&
     my_video_surface_current(renderer.renderer,renderer.info.epoch)&&!my_video_parked_frame(renderer.renderer)){
   lostStillEpoch=renderer.info.epoch;lostStillPts=renderer.info.pts;
  }
  hiddenStillRetained=false;
  makeCurrent();renderer.cleanup(context()->extraFunctions());
  presentationVao.destroy();edgeProgram.reset();prefilterProgram.reset();reduceProgram.reset();adjustedPresentation.reset();presentation.reset();
  presentationNeutral=false;adjustedAttempted=false;adjustmentsDirty=true;doneCurrent();
 }
public:
 Video(void* handle,QWidget* parent):QOpenGLWidget(parent),player(handle){
  QSurfaceFormat f;f.setDepthBufferSize(0);f.setStencilBufferSize(0);f.setSamples(0);setFormat(f);
  setMinimumSize(320,180);setFocusPolicy(Qt::StrongFocus);setUpdateBehavior(QOpenGLWidget::PartialUpdate);
  connect(this,&QOpenGLWidget::frameSwapped,this,[this]{
   if(const auto epoch=std::exchange(pendingSwapEpoch,uint64_t{0})){
    const auto upload=std::exchange(pendingSwapUpload,uint64_t{0});
    const auto pts=std::exchange(pendingSwapPts,0.);
    QA_ONLY(const auto route=std::exchange(pendingSwapRoute,UploadRoute::Cpu);)
    drawReceipt.composed(upload,epoch);
    if(my_video_presented(player,epoch)){
     QA_ONLY(++uniqueSwaps;
     const auto stamp=myvidPerfMonotonicNs();
     if(lastSwapEpoch!=epoch)uniqueSwapGapNs=0;else if(lastUniqueSwapNs)uniqueSwapGapNs=qMax(uniqueSwapGapNs,stamp-lastUniqueSwapNs);
     lastUniqueSwapNs=stamp;)
     lastSwapEpoch=epoch;lastSwapPts=pts;
     QA_ONLY(
     switch(route){
      case UploadRoute::Cpu: ++cpuUploadSwaps;break;
      case UploadRoute::CudaCopy: ++cudaCopySwaps;break;
      case UploadRoute::VaapiImport: ++vaapiDmaSwaps;break;
     }
     lastSwapSteadyNs=std::chrono::duration_cast<std::chrono::nanoseconds>(
         std::chrono::steady_clock::now().time_since_epoch()).count();)
    } QA_ONLY(else if(seekDemand){++rejectedSeekSwaps;})
   }
#ifdef MYVID_QA
   if(profile){
    const auto now=std::chrono::steady_clock::now();
    if(swaps++)swapCadence.add(std::chrono::duration_cast<std::chrono::nanoseconds>(now-lastSwap).count());
    lastSwap=now;
   }
#endif
   if(!importRetry.isActive()&&nativePending())requestPaint();
   // A completed swap can be the last event after a stale pending upload
   // drains. The gate cheaply rejects normal playback and coalesces with
   // snapshot or notifier admission before its one-shot timer runs.
   readmitIdleReclaim();
  });
  const int fd=my_display_fd(player);
  if(fd>=0){
   displayEvents=new QSocketNotifier(fd,QSocketNotifier::Read,this);
   displayEvents->setEnabled(false);
   connect(displayEvents,&QSocketNotifier::activated,this,[this]{
    my_display_drain(player);subtitleRetries=0;requestPaint();readmitIdleReclaim();
   });
  }
  importRetry.setSingleShot(true);importRetry.setTimerType(Qt::PreciseTimer);
  connect(&importRetry,&QTimer::timeout,this,[this]{requestPaint();});
  idleReclaim.setSingleShot(true);
  connect(&idleReclaim,&QTimer::timeout,this,[this]{
   if(!noVideo||retired){idleGate.cancel();return;}
   if(!canDemand()||!context()){idleGate.defer();return;}
   if(nativePending()||!my_video_idle_current(player)){
    if(idleGate.retryBusy())idleReclaim.start(100);
    return;
   }
   // The exact idle receipt was rechecked above. A failed GL acquisition
   // is not native busy; do not spin it from every snapshot. A later real
   // exposure or new stop can admit a fresh bounded attempt.
   idleGate.cancel();
   makeCurrent();
   if(QOpenGLContext::currentContext()==context()){
    renderer.reclaimIdle(context()->extraFunctions());QA_ONLY(++idleReclaims;)
    doneCurrent();requestPaint();
   }
  });
  videoTick.setTimerType(Qt::PreciseTimer);
  connect(&videoTick,&QTimer::timeout,this,[this]{
   if(seekDemand&&seekFrameDeadline.hasExpired(2200))endSeekFrame();
   if(nativePending())requestPaint();
  });
 }
 ~Video(){retire();}
 void retire(){retired=true;renderer.edgeRetry.retireStatic();renderer.compactRetry.retireStatic();idleReclaim.stop();my_video_expect(player,false);if(displayEvents)displayEvents->setEnabled(false);QObject::disconnect(aboutToDestroy);releaseGl();}
 void showEvent(QShowEvent* event)override{
  QOpenGLWidget::showEvent(event);if(!retired)applyAvailability(canDemand());
 }
 void hideEvent(QHideEvent* event)override{
  applyAvailability(false);QOpenGLWidget::hideEvent(event);
 }
 void setSurfaceExposed(bool value){surfaceExposed=value;applyAvailability(canDemand());}
 void windowAvailabilityChanged(){applyAvailability(canDemand());}
 bool presentationDemand()const{return canDemand();}
 bool preparedIdle()const{return !context()&&!renderer.renderer&&!presentation&&!hasHiddenRecreatableStorage()&&!videoTick.isActive()&&!importRetry.isActive()&&!idleReclaim.isActive()&&(!displayEvents||!displayEvents->isEnabled())&&!paintPosted&&!demandVisible&&!canDemand();}
 QA_ONLY(unsigned hiddenVisualReclaims()const{return hiddenReclaims;})
 bool hasVisualPlanes()const{return renderer.haveFrame||renderer.planes[0]||renderer.planes[1]||renderer.planes[2]||renderer.subtitleTexture||renderer.history||renderer.prefilter||renderer.embedded[0]||renderer.embedded[1];}
 bool hiddenReleaseDeferred()const{return hiddenReleasePending;}
 bool hiddenAuthoritativeStill()const{return hiddenStillRetained&&renderer.haveFrame;}
 bool hasHiddenRecreatableStorage()const{
  const bool edgeStorage=renderer.embedded[0]||renderer.embedded[1];
  return renderer.subtitleTexture||renderer.history||renderer.prefilter||
      (edgeStorage&&!(hiddenStillRetained&&renderer.onlyHeldEncodedProof()));
 }
 void retireHiddenStillIfReady(){
  if(demandVisible||!renderer.renderer)return;
  if(my_video_hidden_park_ready(renderer.renderer)||(hiddenStillRetained&&
      (!my_video_surface_current(renderer.renderer,renderer.info.epoch)||my_video_parked_frame(renderer.renderer))))releaseHiddenVisual();
 }
#ifdef MYVID_QA
 // Test-only deliberate loss of the sole retained texture, equivalent to
 // what aboutToBeDestroyed records for an actual hidden context loss.
 bool testDropAuthoritativeStill(){
  if(canDemand()||!hiddenStillRetained||!renderer.haveFrame||!context())return false;
  makeCurrent();if(QOpenGLContext::currentContext()!=context())return false;
  lostStillEpoch=renderer.info.epoch;lostStillPts=renderer.info.pts;
  renderer.reclaimIdle(context()->extraFunctions());
  hiddenStillRetained=false;doneCurrent();return true;
 }
#endif
 bool takeLostStill(double& pts){
  if(!lostStillEpoch||!renderer.renderer||!canDemand())return false;
  if(renderer.haveFrame||!my_video_surface_current(renderer.renderer,lostStillEpoch)||my_video_parked_frame(renderer.renderer)){lostStillEpoch=0;return false;}
  pts=lostStillPts;lostStillEpoch=0;return std::isfinite(pts)&&pts>=0;
 }
 void setNoVideo(bool value){
  if(value==noVideo){if(value)readmitIdleReclaim();return;}
  noVideo=value;idleGate.cancel();
  if(!value){idleReclaim.stop();return;}
  if(!canDemand()){idleGate.defer();clearVideo();return;}
  clearVideo();
  // Confirmed idle/video-off retains no still. A rapid new open can
  // cancel this idle retirement before allocations are destroyed.
  idleReclaim.start(300);
 }
 void setPlaybackDemand(bool active){if(playDemand!=active){QA_ONLY(if(!active)lastUniqueSwapNs=0;)playDemand=active;if(active){renderer.edgeRetry.retireStatic();renderer.compactRetry.retireStatic();}my_video_set_rgba_reuse(renderer.renderer,active);refreshWatchdog();if(active&&nativePending())requestPaint();else if(!active)queueStaticEdgeRetry();}}
 void startSeekFrame(){renderer.edgeRetry.retireStatic();renderer.compactRetry.retireStatic();seekEffectResume.clear();renderer.invalidateEmbedded();retirePresentationReceipt();seekDemand=true;seekFrameDeadline.start();refreshWatchdog();requestPaint();}
 void endSeekFrame(){
  if(!seekDemand)return;
  seekDemand=false;refreshWatchdog();
  // The last decoded frame may already have swapped while seekDemand
  // suppressed encoded ambience. A paused/static queue has no new frame
  // notification. Repaint that retained current frame once; requestPaint
  // coalesces it with any existing display/import update. The native epoch
  // check is only one atomic read, and only if an actual paint suppressed.
  if(seekEffectResume.settle([this]{
   return renderer.ambient&&canDemand()&&!noVideo&&renderer.haveFrame&&!renderer.clearFrame&&
       renderer.renderer&&my_video_surface_current(renderer.renderer,renderer.info.epoch);
  }))requestPaint();
 }
 bool seekingFrame()const{return seekDemand;}
 bool expectsSeekSwap()const{return canDemand()&&renderer.renderer&&presentation;}
 uint64_t presentedEpoch()const{return lastSwapEpoch;}
 double presentedPts()const{return lastSwapPts;}
 QA_ONLY(qint64 presentedSteadyNs()const{return lastSwapSteadyNs;}
 uint64_t staleSeekPaints()const{return rejectedSeekSwaps;})

 bool colorAdjustmentsUnavailable()const{return activeAdjustments&&presentationNeutral&&adjustedAttempted&&!adjustedPresentation;}
 void resetAmbient(){
  // The queue serial can arrive after the first paints of the new epoch.
  // updateTextures already reset admission on that transition. Preserve
  // the new detector history even when no more paused frames will arrive.
  if(!renderer.haveFrame||renderer.clearFrame||!renderer.renderer||
     !my_video_surface_current(renderer.renderer,renderer.info.epoch)){
   seekEffectResume.clear();
   renderer.resetEffectAdmission();
  }
  requestPaint();
 }
 bool hasCurrentSwap()const{
  return lastSwapEpoch&&renderer.renderer&&my_video_surface_current(renderer.renderer,lastSwapEpoch);
 }
 void clearVideo(){seekEffectResume.clear();renderer.resetEffectAdmission();retirePresentationReceipt();renderer.clearFrame=true;requestPaint();}
 void setAdjustment(const QByteArray& key,int value){
  const int old=adjustments.value(key);
  if(old==value)return;
  activeAdjustments+=int(value!=0)-int(old!=0);
  if(value)adjustments.insert(key,value);else adjustments.remove(key);
  adjustmentsDirty=true;requestPaint();
 }
 void setAmbient(bool on){if(renderer.ambient!=on){seekEffectResume.clear();if(on)renderer.resetEffectAdmission();else {renderer.edgeRetry.retireStatic();renderer.compactRetry.retireStatic();renderer.invalidateEmbedded();}renderer.ambient=on;requestPaint();}}
#ifdef MYVID_QA
 // Isolated self-test only: exercise the very same failure admission path
 // as a real edge bind/draw error without touching a user frame or driver.
 void testFailNextEdge(){if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1")return;renderer.testFailEdge=true;renderer.invalidateEmbedded();requestPaint();}
 void testFailNextEdgeProgram(){if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1")return;testFailEdgeFactory=true;renderer.invalidateEmbedded();requestPaint();}
 // Actual static reproject test: keep the exact read receipt intact and
 // let QWidget's real resize, not a test-only stale epoch, demand a pass.
 void testFailEdgeProgramOnResize(unsigned failures=1){if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1")return;testFailEdgeFactory=failures;}
 unsigned testEdgeStaticPermits()const{return testStaticRetryPermits;}
 void testFailCompactProgramOnDemand(unsigned failures=1){if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("MYVID_COMPACT_STATIC_RETRY_TEST")!="1")return;testFailCompactFactory=failures;}
 unsigned testCompactProgramAttempts()const{return testCompactFactoryAttempts;}
 unsigned testCompactStaticPermits()const{return testCompactPermitCount;}
 unsigned testCompactFailures()const{return renderer.compactRetry.failureCount();}
 bool testCompactDemanded()const{return renderer.compactRetry.demanded();}
 bool testCompactReady()const{return renderer.usableHistory();}
 unsigned testEdgeProgramAttempts()const{return testEdgeFactoryAttempts;}
 bool testEdgeReady()const{return renderer.embeddedReady&&renderer.embeddedEpoch==renderer.info.epoch&&renderer.haveFrame;}
 bool testEdgeExhausted()const{return renderer.edgeRetry.current().exhausted();}
 unsigned testEdgeFailures()const{return renderer.edgeRetry.current().failures;}
 struct TestDrawProbe { bool failed,retry,recovered,cleared;uint64_t upload,epoch; };
 bool armPresentationFailureSelftest(){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("MYVID_PRESENTATION_FAILURE_TEST")!="1")return false;
  testDrawArmed=true;testDrawFailed=testDrawRetry=testDrawRecovered=testDrawCleared=false;testDrawUpload=testDrawEpoch=0;return true;
 }
 TestDrawProbe testPresentationFailureProbe()const{
  return {testDrawFailed,testDrawRetry,testDrawRecovered,testDrawCleared,testDrawUpload,testDrawEpoch};
 }
 struct TestEdgeProbe {
  bool geometry=false,read=false,glow=false,state=false;
  int width=0,height=0,x=0,y=0,red=-1,green=-1,blue=-1,depth[2]={-1,-1},confidence[2]={-1,-1};
  bool outerRead=false;
  int outerRed=-1,outerGreen=-1,outerBlue=-1,descriptorDepth[2]={-1,-1},descriptorConfidence[2]={-1,-1};
  double margin=0;
 };
 struct TestSubtitleViewportProbe {
  QSize target,crop;QVector4D rect;uint64_t id=0,bytes=0;bool exact=false;
 };
 TestSubtitleViewportProbe testSubtitleViewportProbe(){
  TestSubtitleViewportProbe out{subtitleViewport,QSize(int(renderer.subtitleWidth),int(renderer.subtitleHeight)),renderer.subtitleRect,
    renderer.subtitleId,renderer.subtitleTexture?4ull*renderer.subtitleWidth*renderer.subtitleHeight:0,false};
  // Explicit private selftest only: inspect, never acquire, the exact
  // receipt already retained by paint. No new native bitmap or GL upload.
  if(renderer.renderer&&out.id)out.exact=my_video_subtitle_receipt_current(renderer.renderer,out.id);
  return out;
 }
 quint64 testEdgeUploads()const{return renderer.uploads;}
 bool testHeldEncodedProof()const{return renderer.heldEncodedProof;}
 bool testOnlyHeldEncodedProof()const{return renderer.onlyHeldEncodedProof();}
 GLuint testEdgeTexture()const{return renderer.embeddedTexture();}
 quint64 testEdgeStateUpload()const{return renderer.embeddedUpload;}
 bool testHoldableEncodedStill()const{
  return qEnvironmentVariable("MYVID_ISOLATED_TEST")=="1"&&renderer.renderer&&renderer.currentEncodedProof()&&
     my_video_surface_current(renderer.renderer,renderer.info.epoch)&&!nativePending()&&!my_video_parked_frame(renderer.renderer);
 }
 quint64 testBlankPaints()const{return testBlankPaintCount;}
 TestEdgeProbe testEdgeProbe(bool external,bool blank=false,bool mixed=false){
  TestEdgeProbe out;
  // Synthetic private test only. Never force paintGL/grabFramebuffer: that
  // can consume real queued frames without a corresponding native swap.
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||(blank?(!testBlankStorage||renderer.haveFrame):!renderer.haveFrame)||!context()||!context()->isValid()||width()<1||height()<1)return out;
  const double ar=frameAspect();
  const double fit=qMin(double(height()),width()/ar),margin=(height()-fit)/2.;
  out.margin=margin;out.geometry=blank?true:((external||mixed)?margin>=4.:margin*devicePixelRatioF()<=.5);
  const auto target=QSize(qRound(width()*devicePixelRatioF()),qRound(height()*devicePixelRatioF()));
  out.width=target.width();out.height=target.height();
  const auto fbo=defaultFramebufferObject();
  if(!fbo||fbo!=lastReportedFbo||target!=lastReportedTarget||target.isEmpty()||lastReportedTargetSamples)return out;
  const double sampleY=blank?height()*.5:((external&&!mixed)?margin*.5:margin+fit*.08);
  out.x=target.width()/2;out.y=target.height()-1-qBound(0,qRound(sampleY*target.height()/height()),target.height()-1);
  auto* previous=QOpenGLContext::currentContext();auto* previousSurface=previous?previous->surface():nullptr;
  auto restoreContext=[&](){
   if(previous==context())return QOpenGLContext::currentContext()==previous;
   if(QOpenGLContext::currentContext()==context())doneCurrent();
   if(previous)return previousSurface&&(QOpenGLContext::currentContext()==previous||previous->makeCurrent(previousSurface));
   return QOpenGLContext::currentContext()==nullptr;
  };
  if(previous!=context())makeCurrent();
  if(QOpenGLContext::currentContext()!=context()){restoreContext();return out;}
  auto* gl=context()->extraFunctions();
  GLint readFbo=0,packBuffer=0,alignment=0,rowLength=0,skipRows=0,skipPixels=0;
  gl->glGetIntegerv(GL_READ_FRAMEBUFFER_BINDING,&readFbo);
  gl->glGetIntegerv(GL_PIXEL_PACK_BUFFER_BINDING,&packBuffer);
  gl->glGetIntegerv(GL_PACK_ALIGNMENT,&alignment);
  gl->glGetIntegerv(GL_PACK_ROW_LENGTH,&rowLength);
  gl->glGetIntegerv(GL_PACK_SKIP_ROWS,&skipRows);
  gl->glGetIntegerv(GL_PACK_SKIP_PIXELS,&skipPixels);
  gl->glBindBuffer(GL_PIXEL_PACK_BUFFER,0);gl->glPixelStorei(GL_PACK_ALIGNMENT,1);
  gl->glPixelStorei(GL_PACK_ROW_LENGTH,0);gl->glPixelStorei(GL_PACK_SKIP_ROWS,0);gl->glPixelStorei(GL_PACK_SKIP_PIXELS,0);
  auto readPixel=[&](GLuint handle,int x,int y,int count,GLubyte* bytes){
   gl->glBindFramebuffer(GL_READ_FRAMEBUFFER,handle);
   if(gl->glCheckFramebufferStatus(GL_READ_FRAMEBUFFER)!=GL_FRAMEBUFFER_COMPLETE)return false;
   gl->glReadPixels(x,y,count,1,GL_RGBA,GL_UNSIGNED_BYTE,bytes);
   return gl->glGetError()==GL_NO_ERROR;
  };
  GLubyte pixel[4]={};out.read=out.geometry&&readPixel(fbo,out.x,out.y,1,pixel);
  if(out.read){out.red=pixel[0];out.green=pixel[1];out.blue=pixel[2];
   out.glow=qMax(out.red,qMax(out.green,out.blue))-qMin(out.red,qMin(out.green,out.blue))>12;}
  if(mixed&&out.geometry){
   const int y=target.height()-1-qBound(0,qRound(margin*.5*target.height()/height()),target.height()-1);
   GLubyte exterior[4]={};out.outerRead=readPixel(fbo,out.x,y,1,exterior);
   if(out.outerRead){out.outerRed=exterior[0];out.outerGreen=exterior[1];out.outerBlue=exterior[2];}
  }
  if(testEdgeReady()&&renderer.embedded[renderer.embeddedRead]&&(!mixed||(renderer.edgeTarget==target&&renderer.edgeMode==1))){
   GLubyte states[8]={};out.state=readPixel(renderer.embedded[renderer.embeddedRead]->handle(),0,0,2,states);
   if(out.state)for(int i=0;i<2;++i){out.depth[i]=states[4*i]+256*states[4*i+1];out.confidence[i]=states[4*i+2];}
   if(mixed&&out.state){
    GLubyte descriptor[8]={};out.state=readPixel(renderer.embedded[renderer.embeddedRead]->handle(),0,1,2,descriptor);
    if(out.state)for(int i=0;i<2;++i){out.descriptorDepth[i]=descriptor[4*i]+256*descriptor[4*i+1];out.descriptorConfidence[i]=descriptor[4*i+2];}
   }
  }
  gl->glBindFramebuffer(GL_READ_FRAMEBUFFER,GLuint(readFbo));gl->glBindBuffer(GL_PIXEL_PACK_BUFFER,GLuint(packBuffer));
  gl->glPixelStorei(GL_PACK_ALIGNMENT,alignment);gl->glPixelStorei(GL_PACK_ROW_LENGTH,rowLength);
  gl->glPixelStorei(GL_PACK_SKIP_ROWS,skipRows);gl->glPixelStorei(GL_PACK_SKIP_PIXELS,skipPixels);
  if(!restoreContext()){out.read=false;out.glow=false;out.state=false;out.outerRead=false;}
  return out;
 }


#endif
 double frameAspect()const{
  const auto& info=renderer.info;
  const double sar=std::isfinite(info.sample_aspect)&&info.sample_aspect>0?info.sample_aspect:1.;
  if(!info.width||!info.height)return 1.;
  const double ratio=double(info.width)/info.height*sar;
  return std::isfinite(ratio)&&ratio>0?ratio:double(info.width)/info.height;
 }
 void blurPopups(const std::array<QRect,4>& regions,bool demanded){
  renderer.compactRetry.setOwner(effect_retry::OverlayOwner::Popup,demanded);
  if(renderer.popupRegions!=regions){renderer.compactRetry.retireStatic();renderer.popupRegions=regions;requestPaint();}
 }
 void blurTooltip(QRect r){
  // FrostHints publishes a positive-sized show rectangle and a null
  // rectangle only on actual hide, independent of viewport intersection.
  renderer.compactRetry.setOwner(effect_retry::OverlayOwner::Tooltip,!r.isNull());
  if(renderer.tooltipRegion!=r){renderer.compactRetry.retireStatic();renderer.tooltipRegion=r;requestPaint();}
 }
 void blurOsd(QRect r,bool demanded){
  renderer.compactRetry.setOwner(effect_retry::OverlayOwner::Osd,demanded);
  if(renderer.osdRegion!=r){renderer.compactRetry.retireStatic();renderer.osdRegion=r;requestPaint();}
 }
 QRect tooltipBlurGeometry()const{return renderer.tooltipRegion;}
 void blurStrip(int h,bool demanded){
  renderer.compactRetry.setOwner(effect_retry::OverlayOwner::Strip,demanded);
  if(renderer.strip!=h){renderer.compactRetry.retireStatic();renderer.strip=h;requestPaint();}
 }
 void initializeGL()override{
  aboutToDestroy=connect(context(),&QOpenGLContext::aboutToBeDestroyed,this,[this]{releaseGl();},Qt::DirectConnection);
  presentation=fusedProgram(context(),true);
  presentationNeutral=bool(presentation);
  if(!presentation)presentation=fusedProgram(context());
  if(presentation)presentationVao.create();
  const bool desktopGl=!context()->isOpenGLES();
  renderer.renderer=my_video_renderer_new(player,desktopGl||context()->hasExtension("GL_EXT_texture_norm16"));
  if(desktopGl)my_video_enable_desktop_packed_rgb(renderer.renderer);
  my_video_set_rgba_reuse(renderer.renderer,playDemand);
  if(qEnvironmentVariableIntValue("MYVID_VAAPI_DMABUF")==1){
   if(context()->hasExtension("GL_OES_EGL_image")) my_video_enable_dmabuf(renderer.renderer);
   else fprintf(stderr,"MYVID_DMABUF rejected=GL_OES_EGL_image_missing; copy fallback\n");
  }
  refreshWatchdog();
  if(nativePending())requestPaint();
 }
 void resizeGL(int,int)override{renderer.compactRetry.retireStatic();publishSubtitleViewport();}
 void paintGL()override{
  if(!canDemand())return;
  // Also captures physical DPI changes not delivered as logical resizes,
  // before admitting any new authored subtitle texture.
  publishSubtitleViewport();
  QA_ONLY(MeasureStage measure(profile?&paintCost:nullptr);)
  auto gl=context()->extraFunctions();
  if(hiddenReleasePending){renderer.suspendVisual(gl);hiddenReleasePending=false;hiddenStillRetained=false;restoringHidden=true;QA_ONLY(++hiddenReclaims;)}
  bool advanced=presentation&&renderer.updateTextures(gl QA_ONLY(,profile));
  if(renderer.importBusy){
   if(!importRetry.isActive())importRetry.start(2);
   return;
  }
  if(renderer.subtitleBusy){
   // Do not hold back a decoded frame or its swap just for a bitmap
   // publication. Bound retry work between real readiness/exposure events;
   // a successful/empty/terminal receipt immediately resets this allowance.
   if(subtitleRetries<3&&!importRetry.isActive()){++subtitleRetries;importRetry.start(8);}
  }else{subtitleRetries=0;importRetry.stop();}
  if(advanced&&!my_video_surface_current(renderer.renderer,renderer.info.epoch)){
   renderer.haveFrame=false;renderer.resetHistory=true;advanced=false;
  }
  if(advanced)lostStillEpoch=0;
  if(advanced&&restoringHidden){
   restoringHidden=false;
   // Re-uploading the same exact retained still restores pixels, not a
   // second decoded/presented frame or a duplicate seek receipt.
   if(renderer.info.epoch==lastSwapEpoch&&renderer.info.pts==lastSwapPts)advanced=false;
  }
  if(advanced){clearPendingSwap();drawReceipt.candidate(renderer.uploads,renderer.info.epoch);}
  if(nativePending())requestPaint();
  const auto dpr=devicePixelRatioF();
  const QSize target(qRound(width()*dpr),qRound(height()*dpr));
  const auto targetFbo=defaultFramebufferObject();
  if(!renderer.haveFrame||!presentation){seekEffectResume.clear();gl->glBindFramebuffer(GL_FRAMEBUFFER,targetFbo);reportVideoTarget(gl,targetFbo,target);retirePresentationReceipt();if(renderer.historySampled)my_video_sampled(renderer.renderer);renderer.reclaimBlank(gl);gl->glClearColor(0,0,0,1);gl->glClear(GL_COLOR_BUFFER_BIT);QA_ONLY(if(testBlankStorage&&!renderer.haveFrame)++testBlankPaintCount;)return;}
  {
   int w=renderer.info.width,h=renderer.info.height;
   const double ar=frameAspect();
   double fittedW=qMin(double(width()),height()*ar),fittedH=qMin(double(height()),width()/ar);
   QVector4D rect(float((width()-fittedW)/2/width()),float((height()-fittedH)/2/height()),float(fittedW/width()),float(fittedH/height()));
   const QRect widgetRect(0,0,width(),height());
   const bool marginVisible=renderer.ambient&&((width()-fittedW)*dpr>0.5||(height()-fittedH)*dpr>0.5);
   const bool popupVisible=std::any_of(renderer.popupRegions.begin(),renderer.popupRegions.end(),[&](const QRect& r){return r.intersects(widgetRect);});
   const bool overlayVisible=popupVisible||renderer.tooltipRegion.intersects(widgetRect)||renderer.osdRegion.intersects(widgetRect)||renderer.strip>0;
   const bool softVisible=marginVisible||overlayVisible;
   // The fused shader owns output quantization/dither. Match the reference
   // shader fixtures: a second driver-dependent dither may alter the shared
   // RGB threshold, including on an RGBA8 history fallback.
   gl->glDisable(GL_DITHER);
   const int knownEdgeAxis=marginVisible?(fittedH<height()?1:2):0;
   const bool embeddedCandidate=seekEffectResume.painted(renderer.ambient,seekDemand,knownEdgeAxis);
   if(!embeddedCandidate&&(renderer.embedded[0]||renderer.embedded[1]))renderer.clearEmbedded(); // retire before expanding compact budget
   auto programs=[this](RenderPass pass){return effectProgram(pass);};
   auto retryCompact=[this](const NativeSurface::CompactGeometry& geometry,QRectF fitted,QSize viewport,QSize physicalFit,bool embedded){queueStaticCompactRetry(geometry,fitted,viewport,physicalFit,embedded);};
   const bool compactBoundaryClear=renderer.updateHistory(gl,programs,presentationVao,advanced,overlayVisible,embeddedCandidate,!playDemand&&!seekDemand,QRectF((width()-fittedW)/2,(height()-fittedH)/2,fittedW,fittedH),size(),QSize(qRound(fittedW*dpr),qRound(fittedH*dpr)),retryCompact);
   // Same tiny edge storage for known external margins or conservatively
   // detected encoded borders. Popup visibility never changes the strip.
   // A context that did not clear its compact error flags cannot give
   // an independent edge-failure receipt. Keep its retry budget intact.
   const bool edgeReady=compactBoundaryClear&&renderer.updateEmbedded(gl,programs,presentationVao,embeddedCandidate,seekDemand,!playDemand&&!seekDemand,rect,knownEdgeAxis,target);
   QA_ONLY(renderer.peakDrawEffectBytes=qMax(renderer.peakDrawEffectBytes,renderer.totalEffectBytes());)
   if(compactBoundaryClear&&embeddedCandidate&&!edgeReady)queueStaticEdgeRetry();
   const bool embeddedReady=edgeReady&&!seekDemand;
   gl->glBindFramebuffer(GL_FRAMEBUFFER,targetFbo);reportVideoTarget(gl,targetFbo,target);gl->glViewport(0,0,target.width(),target.height());
   gl->glDisable(GL_BLEND);gl->glDisable(GL_SCISSOR_TEST);gl->glDisable(GL_DEPTH_TEST);gl->glDisable(GL_STENCIL_TEST);gl->glDisable(GL_CULL_FACE);
   auto bind=[&](int unit,GLuint tex){gl->glActiveTexture(GL_TEXTURE0+unit);gl->glBindSampler(unit,0);gl->glBindTexture(GL_TEXTURE_2D,tex);};
   auto history=renderer.usableHistory()?renderer.history.get():nullptr;if(history){bind(3,history->texture());bind(7,renderer.prefilter->texture());}
   else if(softVisible){bind(3,0);bind(7,0);}
   if(edgeReady)bind(9,renderer.embeddedTexture());
   if(activeAdjustments&&presentationNeutral&&!adjustedAttempted){
    adjustedAttempted=true;
    adjustedPresentation=fusedProgram(context());
    if(!adjustedPresentation)qWarning()<<"MyVid: color adjustments unavailable; showing the unadjusted video";
   }
   auto* drawProgram=activeAdjustments&&adjustedPresentation?adjustedPresentation.get():presentation.get();
   const bool drawsAdjustments=!presentationNeutral||drawProgram==adjustedPresentation.get();
   const auto currentDraw=[&]{return renderer.renderer&&my_video_surface_current(renderer.renderer,renderer.info.epoch);};
   auto sampled=[&]{if(renderer.info.dma_buf||renderer.historySampled)my_video_sampled(renderer.renderer);};
   auto failDraw=[&]{
    clearPendingSwap();
    effect_retry::drainErrorBoundary([&]{return gl->glGetError();});
    const bool sameRetry=drawReceipt.failed(renderer.uploads,renderer.info.epoch,currentDraw());
    if(sameRetry)requestPaint();
    return sameRetry;
   };
   if(!drawProgram->bind()){sampled();failDraw();return;}
   renderer.bindVideo(*drawProgram,gl);
   drawProgram->setUniformValue(drawProgram->u.embeddedEnabled,embeddedReady?1:0);drawProgram->setUniformValue(drawProgram->u.externalEdgeAxis,knownEdgeAxis);drawProgram->setUniformValue(drawProgram->u.externalEdgeReady,edgeReady&&knownEdgeAxis!=0?1:0);drawProgram->setUniformValue(drawProgram->u.videoRect,rect);
   drawProgram->setUniformValue(drawProgram->u.subtitleVisible,renderer.subtitleId?1:0);
   if(renderer.subtitleId){
    bind(4,renderer.subtitleTexture);
    drawProgram->setUniformValue(drawProgram->u.subtitleRect,renderer.subtitleRect);
   }
   // The fragment shader reads coverage geometry only with positive
   // overlay strength. Refresh every active rectangle on the first draw
   // after a hidden interval, program switch or compact-pass recovery.
   const bool overlayActive=overlayVisible&&history;
   if(overlayActive){
    auto region=[&](QRect r){return QVector4D(float(r.x())/width(),float(height()-r.y()-r.height())/height(),float(r.width())/width(),float(r.height())/height());};
    const auto& u=drawProgram->u;
    const auto& panels=renderer.popupRegions;
    int popups=0;for(const auto& r:panels)if(!r.isEmpty())++popups;
    drawProgram->setUniformValue(u.popupCount,popups);
    drawProgram->setUniformValue(u.overlayRect,region(panels[0]));
    if(popups>1)drawProgram->setUniformValue(u.nestedOverlay1,region(panels[1]));
    if(popups>2)drawProgram->setUniformValue(u.nestedOverlay2,region(panels[2]));
    if(popups>3)drawProgram->setUniformValue(u.nestedOverlay3,region(panels[3]));
    drawProgram->setUniformValue(u.tooltipRect,region(renderer.tooltipRegion));
    drawProgram->setUniformValue(u.osdRect,region(renderer.osdRegion));
    drawProgram->setUniformValue(u.stripRect,region(QRect(0,height()-renderer.strip,width(),renderer.strip)));
    drawProgram->setUniformValue(u.overlayRadiusPx,float(8.0*dpr));
   }
   drawProgram->setUniformValue(drawProgram->u.targetPixels,QVector2D(target.width(),target.height()));
   drawProgram->setUniformValue(drawProgram->u.outputQuantization,outputQuantization);
   drawProgram->setUniformValue(drawProgram->u.ambientHistoryMissing,history?0:1);
   if(history)renderer.compactUniforms(*drawProgram,gl,RenderPass::Presentation);
   else{
    const int historyW=qBound(1,(w+47)/48,80),historyH=qBound(1,(h+47)/48,45);
    drawProgram->setUniformValue(drawProgram->u.compactMode,0);
    drawProgram->setUniformValue(drawProgram->u.backdropTexel,QVector2D(1.f/historyW,1.f/historyH));
   }
   const bool applyAdjustments=drawsAdjustments&&adjustmentsDirty;
   if(applyAdjustments){
    drawProgram->setUniformValue("brightness",adjustments.value("brightness")/100.f);
    drawProgram->setUniformValue("contrast",1.f+adjustments.value("contrast")/100.f);
    drawProgram->setUniformValue("saturation",1.f+adjustments.value("saturation")/100.f);
    drawProgram->setUniformValue("gammaValue",float(std::pow(2.0,adjustments.value("gamma")/100.0)));
    drawProgram->setUniformValue("hue",float(adjustments.value("hue")*3.141592653589793/100.0));
   }
   drawProgram->setUniformValue(drawProgram->u.ambientStrength,marginVisible?0.8f:0.f);drawProgram->setUniformValue(drawProgram->u.overlayStrength,overlayActive?1.f:0.f);

   QA_ONLY(const bool inject=advanced&&std::exchange(testDrawArmed,false);)
   presentationVao.bind();gl->glDrawArrays(GL_TRIANGLES,0,QA_ONLY(inject?-1:)3);presentationVao.release();drawProgram->release();gl->glActiveTexture(GL_TEXTURE0);
   // The actual draw owns this receipt. A successful decoded upload is
   // not enough, and a failed draw cannot earn a stale Qt swap receipt.
   const bool drawSucceeded=gl->glGetError()==GL_NO_ERROR;
   sampled(); // optional effects may already have sampled a DMA image
   if(!drawSucceeded){
    QA_ONLY(const bool sameRetry=)failDraw();
    QA_ONLY(if(inject){
     testDrawFailed=true;testDrawRetry=sameRetry;testDrawCleared=!pendingSwapEpoch&&!pendingSwapUpload;
     testDrawUpload=renderer.uploads;testDrawEpoch=renderer.info.epoch;
    })
    return;
   }
   if(applyAdjustments)adjustmentsDirty=false;
   const bool current=currentDraw();
   if(!current)clearPendingSwap();
   const auto drawn=drawReceipt.drawn(renderer.uploads,renderer.info.epoch,current);
   QA_ONLY(if(testDrawFailed&&!testDrawRecovered&&drawn==presentation_receipt::Drawn::First&&
      renderer.uploads==testDrawUpload&&renderer.info.epoch==testDrawEpoch)testDrawRecovered=true;)
   if(drawn!=presentation_receipt::Drawn::None){
    pendingSwapEpoch=renderer.info.epoch;pendingSwapPts=renderer.info.pts;pendingSwapUpload=renderer.uploads;
    QA_ONLY(pendingSwapRoute=renderer.info.software?UploadRoute::Cpu:
        renderer.info.dma_buf?UploadRoute::VaapiImport:UploadRoute::CudaCopy;)
   }
   if(drawn==presentation_receipt::Drawn::First){
    everPainted=true;
    QA_ONLY(++uniquePaints;
    if(!renderer.info.software)++hardwareSurfacePaints;
    if(!firstPaintNs)firstPaintNs=std::chrono::duration_cast<std::chrono::nanoseconds>(
        std::chrono::steady_clock::now().time_since_epoch()).count();)
   }
  }
 }
#ifdef MYVID_QA
 // The diagnostics describe only already admitted renderer objects and the
 // last observed Qt color attachment. No GL context acquisition, GPU query,
 // decoder inspection, media identity or playback control on this path.
 QVariantMap memoryMetrics()const{
  QVariantMap out;
  auto put=[&](const char* key,uint64_t value){out.insert(QString::fromLatin1(key),QVariant::fromValue(qulonglong(value)));};
  auto storage=[](const std::unique_ptr<QOpenGLFramebufferObject>& f)->uint64_t{
   if(!f||!f->isValid())return 0;
   const auto fmt=f->format();
   const auto internal=fmt.internalTextureFormat();
   const unsigned bytes=internal==GL_RGBA16F?8:internal==GL_RGBA8||internal==GL_RGBA||internal==GL_RGB10_A2?4:0;
   return video_memory::image(f->width(),f->height(),bytes,qMax(1,fmt.samples()));
  };
  const bool allocated=renderer.planes[0]!=0;
  const bool current=renderer.haveFrame&&renderer.renderer&&my_video_surface_current(renderer.renderer,renderer.info.epoch);
  const auto metrics=uploadMetrics();
  for(auto it=metrics.constBegin();it!=metrics.constEnd();++it)out.insert(it.key(),it.value().toInteger());
  put("video_widget_created",1);put("surface_demand_visible",demandVisible);
  put("hidden_still_retained",hiddenStillRetained);put("hidden_release_pending",hiddenReleasePending);
  put("current_frame_valid",current);put("video_planes_present",allocated);
  // These are the last allocated visible raster/texture dimensions, not
  // coded decoder dimensions or the driver's padded plane stride.
  put("frame_raster_width",allocated?renderer.info.width:0);put("frame_raster_height",allocated?renderer.info.height:0);
  put("frame_ten_bit",allocated&&renderer.info.ten_bit);put("frame_layout",allocated?renderer.info.layout:0);
  put("frame_bit_shift",allocated?renderer.info.shift:0);put("frame_cpu_upload",allocated&&renderer.info.software);
  put("frame_imported_dmabuf",allocated&&renderer.info.dma_buf);
  put("video_plane_nominal_bytes",allocated?video_memory::planes(renderer.info.width,renderer.info.height,renderer.info.layout,renderer.info.ten_bit,renderer.info.dma_buf):0);
  // Renderer-owned CPU conversion backing, lower bound only; swscale
  // internals and allocator padding are not observable here.
  put("cpu_rgba_conversion_pitched_bytes",renderer.renderer?my_video_cpu_rgba_scratch_pitched_bytes(renderer.renderer):0);
  put("history_nominal_bytes",storage(renderer.history));put("prefilter_nominal_bytes",storage(renderer.prefilter));
  put("phase_grid_nominal_bytes",0);put("stack_input_nominal_bytes",0);put("stack_output_nominal_bytes",0);put("stack_scratch_nominal_bytes",0);
  put("compact_effect_nominal_bytes",renderer.effectBytes());put("total_effect_nominal_bytes",renderer.totalEffectBytes());put("compact_effect_packed",renderer.history&&renderer.compactPacked);
  put("compact_effect_crop_width",renderer.compactCrop.width());put("compact_effect_crop_height",renderer.compactCrop.height());
  put("subtitle_nominal_bytes",renderer.subtitleTexture?video_memory::image(renderer.subtitleWidth,renderer.subtitleHeight,4):0);
  put("embedded_detection_nominal_bytes",storage(renderer.embedded[0])+storage(renderer.embedded[1]));
  put("embedded_detector_ready",renderer.embeddedReady);put("edge_strip_packed",renderer.embeddedReady&&renderer.edgePacked);
  put("qt_target_observed",lastReportedFbo!=0);put("qt_target_observed_width",qMax(0,lastReportedTarget.width()));
  put("qt_target_observed_height",qMax(0,lastReportedTarget.height()));put("qt_target_observed_bits",lastReportedTargetBits);
  put("qt_target_observed_samples",lastReportedTargetSamples);put("qt_target_observed_nominal_bytes",lastReportedTargetBytes);
  return out;
 }
 QJsonObject uploadMetrics()const{
  return {{"cpu_uploads",qint64(renderer.cpuUploads)},{"cpu_visible_bytes",qint64(renderer.cpuVisibleBytes)},
      {"cpu_plane_uploads",qint64(renderer.cpuPlaneUploads)},{"cuda_copies",qint64(renderer.cudaCopies)},
      {"vaapi_imports",qint64(renderer.vaapiImports)},{"cuda_visible_bytes",qint64(renderer.cudaVisibleBytes)},
      {"plane_sets_created",qint64(renderer.planeAllocations)},{"peak_plane_nominal_bytes",qint64(renderer.peakPlaneBytes)},
      {"peak_draw_effect_nominal_bytes",qint64(renderer.peakDrawEffectBytes)}};
 }
 QJsonObject graphicsMetrics()const{
  QJsonObject result{{"uploaded",qint64(renderer.uploads)},{"qt_swaps",qint64(swaps)},
      {"stack_builds",0},{"stack_bytes",0},{"history_updates",qint64(renderer.historyUpdates)},{"history_cells",qint64(renderer.historyCells)},{"prefilter_cells",qint64(renderer.prefilterCells)},
      {"phase_grid_builds",0},{"phase_grid_paints",0},{"phase_grid_bytes",0},{"compact_effect_bytes",qint64(renderer.effectBytes())},{"total_effect_bytes",qint64(renderer.totalEffectBytes())},
      {"cpu_upload_swaps",qint64(cpuUploadSwaps)},{"cuda_copy_swaps",qint64(cudaCopySwaps)},
      {"vaapi_dmabuf_swaps",qint64(vaapiDmaSwaps)},
      {"prepare",renderer.prepareCost.json()},{"upload",renderer.uploadCost.json()},
      {"paint",paintCost.json()},{"swap_cadence",swapCadence.json()}};
  const auto metrics=uploadMetrics();
  for(auto it=metrics.constBegin();it!=metrics.constEnd();++it)result.insert(it.key(),it.value());
  return result;
 }
#endif
 QImage artworkImage(){
  // Explicit one-shot MPRIS artwork request only. Effects-off does not
  // retain a spare framebuffer or periodically sample the video.
  if(!canDemand()||!context()||!presentation||!renderer.haveFrame||!renderer.renderer||
     !my_video_surface_current(renderer.renderer,renderer.info.epoch))return {};
  makeCurrent();if(QOpenGLContext::currentContext()!=context())return {};
  auto* gl=context()->extraFunctions();QImage image;
  QSize tiny=compact_effects::grid(QSize(renderer.info.width,renderer.info.height),QSize(renderer.info.width,renderer.info.height));
  // Do not exceed the 4K effects budget with even explicit artwork.
  // If all available scratch is in use, keep the existing fallback icon.
  if(!compact_effects::fitsBudget(renderer.effectBytes(),renderer.embeddedBytesLive(),video_memory::image(tiny.width(),tiny.height(),4))){doneCurrent();return {};}
  auto* artwork=effectProgram(RenderPass::Reduce);if(!artwork){doneCurrent();return {};}
  {
   QOpenGLFramebufferObjectFormat fmt;fmt.setInternalTextureFormat(GL_RGBA8);
   QOpenGLFramebufferObject sample(tiny,fmt);
   if(sample.isValid()&&sample.bind()&&artwork->bind()){
    gl->glViewport(0,0,tiny.width(),tiny.height());gl->glDisable(GL_BLEND);gl->glDisable(GL_SCISSOR_TEST);gl->glDisable(GL_DITHER);gl->glDisable(GL_DEPTH_TEST);
    renderer.bindVideo(*artwork,gl);artwork->setUniformValue(artwork->u.compactMode,0);artwork->setUniformValue(artwork->u.embeddedEnabled,0);
    artwork->setUniformValue("prefilterEnabled",0);
    artwork->setUniformValue(artwork->u.backdropTexel,QVector2D(1.f/tiny.width(),1.f/tiny.height()));
    presentationVao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);presentationVao.release();artwork->release();
    if(gl->glGetError()==GL_NO_ERROR)image=sample.toImage();
    if(renderer.info.dma_buf)my_video_sampled(renderer.renderer);
   }
   gl->glBindFramebuffer(GL_FRAMEBUFFER,defaultFramebufferObject());
  }
  doneCurrent();return image;
 }
#ifdef MYVID_QA
 quint64 effectHistoryUpdates()const{return renderer.historyUpdates;}
 quint64 compactEffectBytes()const{return renderer.effectBytes();}
 GLuint videoPlaneName()const{return renderer.planes[0];}
 unsigned confirmedIdleReclaims()const{return idleReclaims;}
 uint64_t presentedFrames()const{return uniquePaints;}
 uint64_t actualSwaps()const{return uniqueSwaps;}
 double maximumUniqueSwapGapMs()const{return double(uniqueSwapGapNs)/1000000.0;}
 uint64_t hardwareSurfacePaintedFrames()const{return hardwareSurfacePaints;}
 qint64 firstPresentedSteadyNs()const{return firstPaintNs;}
 bool testPresentation(){
  if(!presentation||!renderer.renderer)return false;
  auto img=grabFramebuffer();if(img.isNull())return false;
  int colored=0;for(int y=img.height()/4;y<img.height()*3/4;y+=8)for(int x=img.width()/4;x<img.width()*3/4;x+=8){auto c=img.pixelColor(x,y);if(qMax(c.red(),qMax(c.green(),c.blue()))-qMin(c.red(),qMin(c.green(),c.blue()))>20)colored++;}
  bool bounded=renderer.history&&renderer.history->width()<=80&&renderer.history->height()<=45;
  fprintf(stderr,"Fused presentation: colored samples=%d, history bounded=%d\n",colored,bounded);
  if(qEnvironmentVariableIsSet("MYVID_TEST_FRAME"))img.save(qEnvironmentVariable("MYVID_TEST_FRAME"));
  return colored>10&&bounded;
 }
 #endif
 bool hasPaintedFrame()const{return everPainted;}
};
// Snapshot updates reuse the property table and its stable keys. The UI
// receives a complete property object; stale conditional keys are removed.
class PropertyCache {
 // The Rust reader owns one packed arena until the next successful read/drop. Qt
 // records only requested keys and materializes their current text on
 // demand. Never retain a raw pointer/QStringView in a widget.
 struct Value{QString text;size_t index=0;quint64 seen=0,converted=0;};
 mutable QHash<QString,Value> data;
 UiPropertyView current{};
 quint64 generation=0;
 QA_ONLY(mutable quint64 insertions=0,changes=0;)
 QLatin1StringView keyAt(size_t n)const{
  const auto& p=current.properties[n];return QLatin1StringView(current.text+p.keyOffset,qsizetype(p.keyLen));
 }
 QUtf8StringView valueAt(size_t n)const{
  const auto& p=current.properties[n];return QUtf8StringView(current.text+p.valueOffset,qsizetype(p.valueLen));
 }
public:
 // Called before the reader invalidates its arena and before reader drop.
 // If the read fails, Rust preserves the previous arena so restoreView is safe.
 UiPropertyView invalidateView(){return std::exchange(current,{});}
 void restoreView(const UiPropertyView& previous){current=previous;}
 QString get(QLatin1StringView key)const{
#ifdef Q_PROCESSOR_ARM
  auto it=data.find(QString(key));
#else
  auto it=data.find(key);
#endif
  if(it==data.end()){
   Value value;value.converted=generation;
   if(current.valid)for(size_t n=0;n<current.count;++n)if(keyAt(n)==key){
    value.index=n;value.seen=generation;value.text=QString::fromUtf8(valueAt(n));break;
   }
   // All current callers use a finite set of internal property roles.
   // Bound future unknown/read-once names as well.
   if(data.size()>=256)return value.text;
   it=data.insert(QString(key),std::move(value));QA_ONLY(++insertions;)
  }else if(current.valid&&it->seen==generation&&it->converted!=generation){
   const auto text=valueAt(it->index);
   if(QStringView(it->text).compare(text)!=0){it->text=QString::fromUtf8(text);QA_ONLY(++changes;)}
   it->converted=generation;
  }
  return it->text;
 }
 void set(const QString& key,const QString& text){
  auto it=data.find(key);
  if(it==data.end()){data.insert(key,{text,0,generation,generation});QA_ONLY(++insertions;)}
  else{if(it->text!=text){it->text=text;QA_ONLY(++changes;)}it->converted=generation;}
 }
 void update(const UiPropertyView& view){
  ++generation;current=view;
  for(size_t n=0;n<view.count;++n){
   const auto key=keyAt(n);
#ifdef Q_PROCESSOR_ARM
   auto it=data.find(QString(key));
#else
   auto it=data.find(key);
#endif
   if(it==data.end())continue;
   it->seen=generation;it->index=n;
   // Avoid retaining an unusually long, no-longer-used caption/string.
   if(it->text.size()>65536&&valueAt(n).size()<it->text.size()/4){it->text.clear();}
  }
  for(auto it=data.begin();it!=data.end();++it)if(it->seen!=generation){
   if(!it->text.isNull()){it->text.clear();QA_ONLY(++changes;)}it->converted=generation;
  }
 }
 QA_ONLY(quint64 inserts()const{return insertions;}quint64 modified()const{return changes;})
};
class Window:public QMainWindow{
 FrostHints* hints=nullptr;bool ambient=true;PhysicalWheelScale physicalWheel;QA_ONLY(bool wheelTesting=false;qint64 testWheelAngle=0;)UiControlsModel controlModel;QMenuBar* detailed=nullptr;
 void* p;Video* video=nullptr;QWidget* videoHost;Timeline *seek=nullptr;QSlider *volume=nullptr;QLabel *time=nullptr,*status=nullptr;QPushButton *titleLabel=nullptr,*endTime=nullptr,*speedButton=nullptr,*restartButton=nullptr;QWidget *metaHost=nullptr,*leftControls=nullptr,*rightControls=nullptr,*audioControls=nullptr,*auxControls=nullptr,*extraHost=nullptr;QHBoxLayout *metaRow=nullptr,*controlRow=nullptr,*rightGroup=nullptr,*extraRow=nullptr;bool wideTitle=false,compactTransport=false;UiPresentationModel presentationModel;IconButton *play,*mute,*fullButton=nullptr; QPointer<QWidget> effectPopup,inlinePopup,subtitleSearchPanel;QA_ONLY(QPointer<QWidget> nativeScrollProbe;qint64 nativeScrollWire=0;)quint64 subtitleSearchSerial=0;QString subtitleSearchPath;QList<QPointer<QWidget>> popupStack; SubtitleLabel* sampleSubtitle=nullptr; SubtitleLabel* liveSubtitle=nullptr; bool previewActive=false; IconButton* queueButton=nullptr,*subButton=nullptr,*moreButton=nullptr;QPointer<QPushButton> keyboardMenuRow,activeCascade,hoverCascade;QPointer<QDoubleSpinBox> subtitleDelayControl;QTimer cascadeTimer;QWidget* osdHost=nullptr;QLabel* osdLabel=nullptr;QTimer osdTimer,subtitlePrefsTimer,controlPrefsTimer;QString subtitleFamily;QColor subtitleForeground=Qt::white,subtitleBackground=Qt::black,subtitleOutlineColor=Qt::black;int subtitleBgAlpha=0;double subtitleOutlineWidth=1.5;bool subtitleBold=true,subtitleItalic=false; QTimer effectTimer; static constexpr const char* effectKeys[5]={"brightness","contrast","saturation","gamma","hue"};QWidget* bar=nullptr;QTimer timer,speedTimer,hideTimer; void* const seekModel=my_ui_seek_new();
 QA_ONLY(QString lastSeekOutcome;)
 // Adopt a single native video host on first media. All video/overlay
 // children remain ordinary Qt widgets within that same host.
 Video* preparedVideo=nullptr;
 QSocketNotifier* openingDisplay=nullptr;
 QPointF lastControlPointer;bool controlPointerKnown=false;
 QTimer scrubTimer;
 SeekUiView seekView()const{return my_ui_seek_view(seekModel);}
 uint64_t seekNow()const{return uint64_t(myvidPerfMonotonicNs());}

 MediaBus* mediaBus=nullptr;
 // Report the user's accepted controls across queue changes. Keep the raw
 // snapshot for backend reconciliation, including old PCM draining at a
 // rate boundary. Reuse command strings for MPRIS between edits.
 QString requestedVolume,requestedSpeed;
 void sendSpeed(int tenths){
  requestedSpeed=QString::number(tenths/10.0,'f',1);
  cmd("set","speed",requestedSpeed);
 }
 void sendVolume(int n){
  requestedVolume=QString::number(backendVolume(n));
  cmd("set","volume",requestedVolume);
 }
 bool movingTrack=false;uint64_t movingTrackRevision=~uint64_t{}; QString artPath,artSource; quint64 artGeneration=0; MprisArtwork artwork;
 void refreshMedia(){
  auto path=get("path");if(path.isEmpty()||tracksSnapshot.isEmpty())return;
  if(movingTrackRevision!=tracksRevision){movingTrackRevision=tracksRevision;movingTrack=false;for(auto v:tracksSnapshot){auto o=v.toObject();if(o.value("type")=="video"&&!o.value("albumart").toBool()&&!o.value("image").toBool()){movingTrack=true;break;}}}
  if(controlModel.media(loadedSerial(),movingTrack)){
   const auto prefs=controlModel.prefs();
   if(qAbs(get("speed").toDouble()-prefs.speed/10.0)>.01)sendSpeed(prefs.speed);
   if(qAbs(get("volume").toDouble()-backendVolume(prefs.volume))>.01)sendVolume(prefs.volume);
  }
  if(!loadedSerial()||(artSource==path&&artGeneration==loadedSerial()))return;
  // A bus which never registered the MPRIS object has no art reader.
  // Do not mark this generation until the asynchronous bus setup succeeds.
  if(QA_ENV_SET("MYVID_HEADLESS_TEST")||!mediaBus||!mediaBus->canPublishArtwork())return;
  artSource=path;artGeneration=loadedSerial();artworkDeferred=false;
  artPath=artwork.fallback();
  if(!artwork.canPreview()||!video||get("vid")=="no")return;
  if(!visualExposed){artworkDeferred=true;return;}
  // Use already-presented pixels, never spawn FFmpeg or reopen a stream.
  QTimer::singleShot(1200,this,[this,path,generation=loadedSerial()]{
   if(artSource!=path||loadedSerial()!=generation||!video||!mediaBus||
      !mediaBus->canPublishArtwork()||!artwork.canPreview())return;
   if(!visualExposed){artworkDeferred=true;return;}
   if(!video->hasPaintedFrame())return;
   const auto frame=video->artworkImage();
   if(frame.isNull()||loadedSerial()!=generation)return;
   const auto output=artwork.preview(generation,frame);
   if(!output.isEmpty())artPath=output;
  });
 }

 PropertyCache properties;void* const snapshotReader=my_ui_snapshot_new();bool ticking=false,tickPending=false;
 QString titleSource,captionSource,statusSource,statusBrief;QFont titleFont,statusFont;int titleWidth=-1,statusWidth=-1,lastRate=-1;
 QString cacheBack,cacheAhead,cacheSummaryText,lastCacheState,lastCacheSummary,lastColorWarning;int lastCacheKind=-1;QLocale cacheLocale;
 QJsonArray tracksSnapshot,playlistSnapshot;
 QSocketNotifier* idleUiEvents=nullptr;
 QPointer<QWindow> exposureWindow;bool exposureKnown=false,visualExposed=true,exposurePosted=false,queueDirty=false,artworkDeferred=false;
 QPointer<QListWidget> queueList;
 uint64_t tracksRevision=0,playlistRevision=0;
 quint64 loadedSerial()const{return seekView().serial;}
 QString get(const char* k){if(qstrcmp(k,"art-url")==0)return artPath;
  if(qstrcmp(k,"subtitle-source")==0)return take(my_prop(p,k));
  const auto raw=properties.get(QLatin1StringView(k));
  if(qstrcmp(k,"pause")==0)return controlModel.immediate(UiControlsModel::Pause,raw=="yes",seekNow())?QStringLiteral("yes"):QStringLiteral("no");
  if(qstrcmp(k,"mute")==0)return controlModel.immediate(UiControlsModel::Mute,raw=="yes",seekNow())?QStringLiteral("yes"):QStringLiteral("no");
  return raw;
 }
 QPoint controlAnchor(QWidget* w)const{return w?w->mapToGlobal(QPoint(w->width()/2,0)):videoHost->mapToGlobal(QPoint(videoHost->width()/2,videoHost->height()-bar->height()));}
 void placeOsd(){
  if(!osdHost||!visualExposed)return;
  const bool hasStatus=!status->isHidden()||!restartButton->isHidden();status->parentWidget()->setVisible(hasStatus);
  const bool visible=!osdLabel->isHidden()||hasStatus;
  osdHost->setAttribute(Qt::WA_TransparentForMouseEvents,restartButton->isHidden());
  if(!visible){if(!osdHost->isHidden())osdHost->hide();if(video)video->blurOsd({},false);refreshPopupBlur();return;}
  const int maxH=qMax(1,videoHost->height()-16);
  osdHost->setMaximumSize(qMax(1,videoHost->width()-8),maxH);
  osdLabel->setMaximumWidth(qMax(80,videoHost->width()-32));osdLabel->setMaximumHeight(qMax(1,maxH-14));
  status->setMaximumWidth(qMax(96,qMin(640,videoHost->width()-40-(!restartButton->isHidden()?restartButton->sizeHint().width()+8:0))));
  status->setMaximumHeight(qMax(1,maxH-14));
  osdHost->adjustSize();osdHost->move(qMax(0,(videoHost->width()-osdHost->width())/2),qBound(0,12,qMax(0,videoHost->height()-osdHost->height())));osdHost->show();osdHost->raise();if(hints)hints->raiseTip();if(video)video->blurOsd(osdHost->geometry(),true);refreshPopupBlur();
 }
 void setStatus(const QString& text){
  if(!status)return;
  if(status->text()==text&&status->isHidden()==text.isEmpty())return;
  status->setText(text);status->setVisible(!text.isEmpty());placeOsd();
 }
 void clearOsd(){osdTimer.stop();if(osdLabel)osdLabel->hide();placeOsd();}
 void refreshPopupBlur(){
  if(!bar||!videoHost||!visualExposed)return;
  std::array<QRect,4> regions{};QRegion lower;
  for(auto* layer:{static_cast<QWidget*>(liveSubtitle),static_cast<QWidget*>(sampleSubtitle),bar})
   if(layer&&layer->isVisible())lower+=layer->geometry();
  for(int i=0;i<popupStack.size()&&i<4;++i)if(auto popup=popupStack[i])if(popup->isVisible()){
   const QRect rect=popup->geometry();
   const QRegion overlap=(lower&QRegion(rect)).translated(-rect.topLeft());
   if(popup->property("myvidTintOverlap").value<QRegion>()!=overlap){popup->setProperty("myvidTintOverlap",QVariant::fromValue(overlap));popup->update();}
   regions[i]=rect;lower+=rect;
  }
  if(osdHost&&osdHost->isVisible())lower+=osdHost->geometry();
  if(hints)hints->setTintOverlap(lower);
  // An actually visible popup still owns demand when its rectangle is
  // temporarily empty or clipped outside the canvas.
  const bool popupDemand=std::any_of(popupStack.begin(),popupStack.end(),[](const auto& popup){return popup&&popup->isVisible();});
  if(video)video->blurPopups(regions,popupDemand);
 }
 void showOsd(const QString& message){if(!visualExposed||!osdLabel||message.isEmpty()||QA_ENV_SET("MYVID_HEADLESS_TEST")||get("path").isEmpty())return;osdLabel->setText(message.left(180));osdLabel->show();placeOsd();osdTimer.start(1500);}
 TimelineClockFormat clockFormat;
 QFont clockBaseFont;
 bool clockLayoutReady=false;
 int clockDpiX=0,clockDpiY=0;
 qreal clockDpr=0;
 void updateTimes(double at,double duration){
  if(std::isfinite(duration)&&duration>0&&std::isfinite(at))at=qBound(0.,at,duration);
  const auto t=presentationModel.times(at,duration,controlModel.speed());
  const auto format=TimelineClockFormat::forSource(duration,at);
  const bool formatChanged=!clockLayoutReady||format!=clockFormat;
  const auto base=bar->font();const auto dpr=time->devicePixelRatioF();
  const int dx=time->logicalDpiX(),dy=time->logicalDpiY();
  const bool fontChanged=!clockLayoutReady||clockBaseFont!=base||clockDpiX!=dx||clockDpiY!=dy||clockDpr!=dpr;
  if(formatChanged||fontChanged){
   clockFormat=format;clockBaseFont=base;clockDpiX=dx;clockDpiY=dy;clockDpr=dpr;clockLayoutReady=true;
   const auto fixed=timelineClockFont(base);
   if(time->font()!=fixed)time->setFont(fixed);
   if(endTime->font()!=fixed)endTime->setFont(fixed);
   const int width=format.width(fixed,time);
   if(time->minimumWidth()!=width||time->maximumWidth()!=width)time->setFixedWidth(width);
   if(endTime->minimumWidth()!=width||endTime->maximumWidth()!=width)endTime->setFixedWidth(width);
  }
  if(formatChanged||(t.dirty&1))time->setText(clockFormat.text(t.left));
  if(formatChanged||(t.dirty&2)){auto label=clockFormat.text(t.right);endTime->setText(t.negative?QStringLiteral("−")+label:label);}
 }
 void updateTitle(){
  if(!controlRow||!metaRow||!rightGroup||!extraRow)return;
  // The transport is an overlay, so its child minimum widths do not
  // constrain the top-level window. Reflow the same buttons before a
  // small Wayland tile can clip them, without changing height on status.
  smallthingz::myvid::reflowTransport(videoHost,{bar,metaHost,leftControls,rightControls,audioControls,auxControls,extraHost,
      titleLabel,metaRow,controlRow,rightGroup,extraRow},wideTitle,compactTransport);
  auto title=get("media-title");if(title.isEmpty())title=tr("Ready to play");
  const int width=qMax(1,titleLabel->width()-12);const auto f=titleLabel->font();
  if(titleSource!=title||titleWidth!=width||titleFont!=f){titleSource=title;titleWidth=width;titleFont=f;const auto label=titleLabel->fontMetrics().elidedText(title,Qt::ElideRight,width).replace("&","&&");if(titleLabel->text()!=label)titleLabel->setText(label);if(titleLabel->toolTip()!=title)titleLabel->setToolTip(title);}
 }
 void mediaInfo(){
  const auto panel=smallthingz::myvid::makeMediaInfoPanel(videoHost);auto pop=panel.popup;
  auto add=[&](const QString& label,const QString& value){smallthingz::myvid::appendMediaInfo(panel,label,value);};
  add(tr("Title"),get("media-title"));add(tr("Duration"),timelineStamp(get("duration").toDouble(),get("duration").toDouble()));
  if(get("video-params/w").toInt()>0)add(tr("Resolution"),get("video-out-params/w")+" × "+get("video-out-params/h"));
  if(get("video-fps").toDouble()>0)add(tr("Frame rate"),QString::number(get("video-fps").toDouble(),'f',2)+" fps");
  if(get("cache-kind")=="ram"){auto bytes=[&](const char* key){return QLocale().formattedDataSize(get(key).toLongLong());};add(tr("Retained cache"),bytes("cache-source-valid-bytes"));add(tr("Behind / ahead"),bytes("cache-retained-backward-bytes")+" / "+bytes("cache-retained-ahead-bytes"));add(tr("Shared RAM limit"),bytes("cache-global-limit-bytes"));}
  for(auto v:tracksSnapshot){const auto trk=v.toObject();const auto type=trk["type"].toString();const auto id=trk["id"].toVariant().toString();
   if(id==get(type=="video"?"vid":type=="audio"?"aid":"sid"))add(type=="video"?tr("Video"):type=="audio"?tr("Audio"):tr("Subtitle"),QStringList{trk["codec"].toString(),trk["lang"].toString(),trk["title"].toString()}.filter(QRegularExpression(".+")).join(" · "));}
  placePopup(pop,controlAnchor(titleLabel));
 }
 bool controlPrefsEnabled()const{return !QA_ENV_SET("MYVID_HEADLESS_TEST")&&!QA_ENV_SET("MYVID_TEST_NO_PREFS");}
 int backendVolume(int requested)const{return QA_ENV_SET("MYVID_QUIET_TEST")?qMin(requested,5):requested;}
 void persistControlPrefs(){
  controlPrefsTimer.stop();if(!controlPrefsEnabled())return;const auto prefs=controlModel.prefs();if(!prefs.dirty)return;
  QSettings settings("myvid","myvid");
  if(prefs.dirty&1)settings.setValue("speed",prefs.speed);
  if(prefs.dirty&2)settings.setValue("volume",prefs.volume);
  settings.sync();
  if(settings.status()==QSettings::NoError)controlModel.commitPrefs(prefs.speed,prefs.volume,prefs.dirty);
  else qWarning("Could not persist playback speed/volume preferences");
 }
 void scheduleControlPrefs(){
  if(controlPrefsEnabled()&&controlModel.prefs().dirty)controlPrefsTimer.start(250);else controlPrefsTimer.stop();
 }
 void setSpeed(int n){
  if(!controlModel.setSpeed(false,n))return;const int rate=controlModel.speed();scheduleControlPrefs();
  sendSpeed(rate);speedButton->setText(requestedSpeed+"×");
  showOsd(tr("Speed: %1×").arg(requestedSpeed));
 }
 void speedSettings(){
  const auto panel=smallthingz::myvid::makeSpeedSettingsPanel(videoHost,controlModel.speed()/10.0,tr("Playback speed"),tr("1 minute plays in %1 seconds"));
  connect(panel.rate,&QDoubleSpinBox::valueChanged,panel.popup,[=,this](double rate){setSpeed(qRound(rate*10));smallthingz::myvid::updateSpeedHint(panel,tr("1 minute plays in %1 seconds"));});
  placePopup(panel.popup,controlAnchor(speedButton));
 }
 void togglePause(){reveal();const bool paused=controlModel.toggle(UiControlsModel::Pause,properties.get(QLatin1StringView("pause"))=="yes",seekNow());play->icon(paused?"play":"pause");cmd("set","pause",paused?"yes":"no");}
 void changeVolume(int n,bool fromWheel=false){physicalWheel.cancelDeferred();const int old=controlModel.prefs().volume;n=controlModel.setVolume(n,seekNow(),fromWheel);{QSignalBlocker b(volume);volume->setValue(n);}volume->setToolTip(tr("Volume: %1%").arg(n));if(old==n)return;scheduleControlPrefs();sendVolume(n);showOsd(tr("Volume: %1%").arg(n));}
 void seekBy(int seconds){cmd("seek",QString::number(seconds),"relative");}
 void toggleMute(){const bool muted=controlModel.toggle(UiControlsModel::Mute,properties.get(QLatin1StringView("mute"))=="yes",seekNow());mute->icon(muted?"mute":"volume");cmd("set","mute",muted?"yes":"no");showOsd(muted?tr("Muted"):tr("Unmuted"));}

 void stopScrub(bool restore){
  if(!seekView().scrubbing)return;
  const auto origin=my_ui_seek_cancel(seekModel,restore);
  scrubTimer.stop();
  seek->setPreviewing(false);
  if(seek->isSliderDown())seek->setSliderDown(false);
  if(video)video->endSeekFrame();
  if(std::isfinite(origin))cmd("seek",QString::number(origin,'f',6),"absolute+exact");
 }
 void offerScrub(){
  const auto ui=seekView();
  if(!ui.canOffer||!video||get("video-params/w").toInt()<=0)return;
  const auto target=QString::number(seek->seekSecondsForSlider(ui.scrubPosition),'f',9);
  const auto ticket=my_seek(p,target.toUtf8().constData(),"absolute+preview");
  if(!ticket)return;
  my_ui_seek_offered(seekModel,ticket,seekNow());
  seek->setPreviewing(true);video->startSeekFrame();
 }
 void moveScrub(int position){
  if(!seekView().scrubbing)return;
  const auto duration=get("duration").toDouble();
  updateTimes(seek->secondsForSlider(position),duration);
  const auto cache=get("cache-kind");
  const auto len=get("cache-source-length-bytes").toULongLong();
  const auto low=get("cache-window-start-bytes").toULongLong(),high=get("cache-window-end-bytes").toULongLong();
  // Byte offsets cannot classify a VBR timeline target as warm. Only
  // a complete, current RAM window proves every target's source bytes.
  const bool likelyWarm=cache=="ram"&&get("cache-sample-stale")!="yes"&&len>0&&low==0&&high==len;
  const bool remote=cache=="ram"||cache=="direct"||cache=="adaptive";
  const auto delay=my_ui_seek_preview(seekModel,position,seekNow(),remote,likelyWarm);
  if(!video||get("video-params/w").toInt()<=0)return;
  if(delay==0){scrubTimer.stop();offerScrub();}
  else if(delay==140||!scrubTimer.isActive())scrubTimer.start(delay);
 }
 uint64_t cmd(const char* a,const QString& b={},const QString& c={},uint64_t expectedSerial=0){
  const QByteArray command(a);
  if(command=="show-text"){showOsd(b);return 0;}
  // A scoped external seek may race a newer backend row. Do not cancel a
  // current scrub or repaint until the backend admits its exact serial.
  if(expectedSerial&&(command!="seek"||loadedSerial()!=expectedSerial))return 0;
  if(!expectedSerial&&seekView().scrubbing&&(command=="seek"||command=="stop"||command=="playlist-next"||command=="playlist-prev"||command=="playlist-play-index"))stopScrub(false);
  if(command=="seek"){
   bool valid=false;const double requested=b.toDouble(&valid);
   if(!valid||!std::isfinite(requested))return 0;
   const double duration=get("duration").toDouble();
   QString wire=b,mode=c;
   const uint8_t targetMode=c.startsWith("relative")?1:c.startsWith("absolute-percent")?2:0;
   const auto target=my_ui_seek_target(seekModel,requested,targetMode,duration,get("time-pos").toDouble());
   if(!std::isfinite(target))return 0;
   if(targetMode==1){wire=QString::number(target,'f',6);mode="absolute+exact";}
   const auto ticket=expectedSerial?my_seek_for_serial(p,wire.toUtf8().constData(),mode.toUtf8().constData(),expectedSerial):
       my_seek(p,wire.toUtf8().constData(),mode.toUtf8().constData());
   if(!ticket)return 0;
   if(expectedSerial)stopScrub(false);
   my_ui_seek_requested(seekModel,ticket,target,seekNow());
   if(video)video->startSeekFrame();
   if(duration>0)seek->setPositionSeconds(target);
   updateTimes(target,duration);
   setStatus(tr("Seeking…"));
   return ticket;
  }
  if(video&&command=="set"&&b=="vid"&&c!="no")video->setNoVideo(false);
  if((video||openingDisplay)&&command=="set"&&(b=="brightness"||b=="contrast"||b=="saturation"||b=="gamma"||b=="hue")){
   if(openingDisplay)finishRemoteSurface();
   properties.set(b,c);video->setAdjustment(b.toUtf8(),c.toInt());
  }
  if(my_cmd(p,a,b.toUtf8().constData(),c.toUtf8().constData())==0&&command=="stop"){
   my_ui_seek_stop_state(seekModel,1);if(video)video->endSeekFrame();
   if(openingDisplay){cancelOpeningDisplay();my_video_expect(p,false);}
  }
  return 0;
 }
 bool handleKey(QKeyEvent* e){
  const auto focus=QApplication::focusWidget();
  const auto mods=e->modifiers();
  const uint8_t flags=(mods&Qt::ShiftModifier?1:0)|(mods&Qt::ControlModifier?2:0)|(mods&Qt::AltModifier?4:0)|(mods&Qt::MetaModifier?8:0)|(mods&~(Qt::ShiftModifier|Qt::ControlModifier|Qt::AltModifier|Qt::MetaModifier)?16:0);
  const uint8_t standard=e->matches(QKeySequence::Paste)?1:e->matches(QKeySequence::Open)?2:e->matches(QKeySequence::Quit)?3:0;
  const auto action=my_ui_key(e->key(),flags,e->isAutoRepeat(),standard,inlinePopup&&focus&&inlinePopup->isAncestorOf(focus),bool(inlinePopup),isFullScreen());
  switch(action.action){
   case 1:closeTopPopup();break;
   case 2:paste();break;
   case 3:files();break;
   case 4:close();break;
   case 5:queue();break;
   case 6:seekBy(action.amount);break;
   case 7:changeVolume(volume->value()+action.amount);break;
   case 8:setSubtitleDelay(presentationModel.subDelay()+action.amount,true);break;
   case 9:setSpeed(controlModel.speed()+action.amount);break;
   case 10:cmd("cycle",action.amount==0?"sid":action.amount==1?"aid":"vid");break;
   case 11:toggleMute();break;
   case 12:togglePause();break;
   case 13:cmd("set","pause",action.amount?"yes":"no");break;
   case 14:cmd("stop");break;
   case 15:cmd(action.amount>0?"playlist-next":"playlist-prev","force");break;
   case 16:cmd("seek",QString::number(action.amount),action.amount?"absolute-percent":"absolute");break;
   case 17:setSpeed(action.amount);break;
   case 18:fullscreen();break;
   case 19:closeInline();break;
   case 20:pasteClipboard();break;
   case 99:break;
   default:return false;
  }
  return true;
 }
 void ambientAction(QMenu* menu){
  auto a=menu->addAction("Ambient mode");a->setCheckable(true);a->setChecked(ambient);
  connect(a,&QAction::toggled,this,[this](bool on){ambient=on;if(video)video->setAmbient(on);cmd("set","sub-use-margins",on?"no":"yes");if(!QA_ENV_SET("MYVID_HEADLESS_TEST"))QSettings("myvid","myvid").setValue("ambient",on);});
 }

 void toggleMenus(){if(inlinePopup){closeInline();return;}contextMenu(videoHost->mapToGlobal(QPoint(videoHost->width()/2,videoHost->height()-bar->height())));}
 void setupMenus(){}
 void setSubtitleDelay(int ms,bool osd=false){presentationModel.setSubDelay(ms);if(subtitleDelayControl){QSignalBlocker b(subtitleDelayControl);subtitleDelayControl->setValue(presentationModel.subDelay()/1000.0);}cmd("set","sub-delay",QString::number(presentationModel.subDelay()/1000.0,'f',3));if(osd)cmd("show-text",QString("Subtitle delay: %1 ms").arg(presentationModel.subDelay()));}
 void setSubtitleScale(double n){presentationModel.setScale(n);updateSample();cmd("set","sub-scale",QString::number(presentationModel.scale(),'f',2));if(!QA_ENV_SET("MYVID_HEADLESS_TEST")&&!QA_ENV_SET("MYVID_TEST_NO_PREFS"))subtitlePrefsTimer.start(250);}
 void setSubtitlePosition(int n){presentationModel.setPos(n);positionBar();if(!QA_ENV_SET("MYVID_HEADLESS_TEST")&&!QA_ENV_SET("MYVID_TEST_NO_PREFS"))subtitlePrefsTimer.start(250);}
 void updateSubtitleFont(QLabel* label){
  auto font=label->font();font.setPixelSize(qBound(12,qRound(videoHost->height()*0.035*presentationModel.scale()),100));font.setBold(subtitleBold);font.setItalic(subtitleItalic);
  if(!subtitleFamily.isEmpty())font.setFamily(subtitleFamily);else font.setFamily(QApplication::font().family());
  if(label->font()!=font){label->setFont(font);label->adjustSize();}
 }
 void applySubtitleStyle(SubtitleLabel* label){
  updateSubtitleFont(label);
  QColor background=subtitleBackground;background.setAlpha(subtitleBgAlpha);
  label->appearance(subtitleForeground,background,subtitleOutlineColor,subtitleOutlineWidth);label->adjustSize();
 }
 void persistSubtitlePrefs(){
  subtitlePrefsTimer.stop();
  if(QA_ENV_SET("MYVID_TEST_NO_PREFS")||QA_ENV_SET("MYVID_HEADLESS_TEST"))return;
  const auto v=presentationModel.prefs();QSettings prefs("myvid","myvid");
  auto setting=[&](const char* key,const QVariant& value){if(prefs.value(key)!=value)prefs.setValue(key,value);};
  setting("subtitleScale",v.scale);setting("subtitlePosition",v.position);setting("subtitleFamily",subtitleFamily);
  setting("subtitleForeground",subtitleForeground.name());setting("subtitleBackground",subtitleBackground.name());setting("subtitleBgAlpha",subtitleBgAlpha);
  setting("subtitleOutlineWidth",subtitleOutlineWidth);setting("subtitleOutlineColor",subtitleOutlineColor.name());
  setting("subtitleBold",subtitleBold);setting("subtitleItalic",subtitleItalic);
 }
 void subtitleStyleChanged(){applySubtitleStyle(sampleSubtitle);applySubtitleStyle(liveSubtitle);updateSample(false);refreshPopupBlur();if(!QA_ENV_SET("MYVID_TEST_NO_PREFS")&&!QA_ENV_SET("MYVID_HEADLESS_TEST"))subtitlePrefsTimer.start(250);}
 void subtitleSettings(){
  const auto prefsView=presentationModel.prefs();
  const auto panel=smallthingz::myvid::makeSubtitleAppearancePanel(videoHost,
      {qRound(prefsView.scale*100),prefsView.position,subtitleFamily.isEmpty()?QApplication::font().family():subtitleFamily,
       subtitleBold,subtitleItalic,subtitleForeground,subtitleBackground,subtitleOutlineColor,subtitleOutlineWidth,subtitleBgAlpha,get("sub-ass-override")=="force"},
      {tr("Top"),tr("Bottom"),tr("Bold"),tr("Italic"),tr(" px"),tr("Off"),tr("Font"),tr("Text size"),tr("Position"),
       tr("Text style"),tr("Text color"),tr("Outline width"),tr("Outline color"),tr("Background color"),tr("Background opacity"),
       tr("Use player styling for ASS (plain text)"),tr("Off: preserve authored ASS styles and positions; Text size scales ordinary dialogue. Explicitly positioned artwork retains its authored size. On: use the player font, colors and position; embedded drawings and layout are omitted."),tr("Reset appearance")});
  auto pop=panel.popup;auto size=panel.size;auto pos=panel.position,opacity=panel.opacity;
  auto fonts=panel.fonts,fg=panel.foreground,bg=panel.background,outlineColor=panel.outlineColor,reset=panel.reset;
  auto bold=panel.bold,italic=panel.italic,style=panel.style;auto outline=panel.outline;
  auto color=[this](QPushButton* btn,QColor* value){connect(btn,&QPushButton::clicked,btn,[this,btn,value]{
   const auto picker=smallthingz::myvid::makeSubtitleColorPanel(videoHost,*value,
       {tr("Color (hex)"),tr("Preview"),tr("Red"),tr("Green"),tr("Blue")});
   auto pop=picker.popup;auto hex=picker.hex;auto buttons=picker.buttons;
   connect(buttons,&QDialogButtonBox::rejected,pop,[this]{closeTopPopup();});connect(buttons,&QDialogButtonBox::accepted,pop,[this,btn,value,hex]{QColor c(hex->text());if(!c.isValid()){hex->setFocus();return;}*value=c;btn->setText(c.name());subtitleStyleChanged();closeTopPopup();});
   placePopup(pop,btn->mapToGlobal(QPoint(btn->width()/2,0)),true);
  });};
  color(fg,&subtitleForeground);color(bg,&subtitleBackground);color(outlineColor,&subtitleOutlineColor);
  connect(fonts,&QPushButton::clicked,pop,[this,fonts]{
   const auto picker=smallthingz::myvid::makeSubtitleFontPanel(videoHost,tr("Find font…"));
   auto panel=picker.popup;auto search=picker.search;auto view=picker.view;
   auto select=[this,fonts,panel](const QModelIndex& index){if(inlinePopup!=panel||!index.isValid())return;subtitleFamily=index.data().toString();fonts->setText(subtitleFamily);subtitleStyleChanged();closeTopPopup();};
   connect(view,&QListView::clicked,panel,select);connect(view,&QListView::activated,panel,select);connect(search,&QLineEdit::returnPressed,panel,[view,select]{if(view->model()->rowCount())select(view->model()->index(0,0));});
   placePopup(panel,fonts->mapToGlobal(QPoint(fonts->width()/2,0)),true);search->setFocus();
  });
  connect(bold,&QCheckBox::toggled,pop,[this](bool on){subtitleBold=on;subtitleStyleChanged();});
  connect(italic,&QCheckBox::toggled,pop,[this](bool on){subtitleItalic=on;subtitleStyleChanged();});
  connect(opacity,&QSlider::valueChanged,pop,[this](int n){subtitleBgAlpha=n;subtitleStyleChanged();});
  connect(outline,&QDoubleSpinBox::valueChanged,pop,[this](double n){subtitleOutlineWidth=n;subtitleStyleChanged();});
  connect(size,&QSpinBox::valueChanged,pop,[=,this](int n){setSubtitleScale(n/100.0);});
  connect(pos,&QSlider::valueChanged,pop,[=,this](int n){setSubtitlePosition(n);});
  connect(style,&QCheckBox::toggled,pop,[this](bool on){cmd("set","sub-ass-override",on?"force":"scale");});
  connect(reset,&QPushButton::clicked,pop,[=,this]{size->setValue(85);pos->setValue(100);style->setChecked(false);subtitleFamily.clear();fonts->setText(QApplication::font().family());bold->setChecked(true);italic->setChecked(false);opacity->setValue(0);outline->setValue(1.5);subtitleForeground=Qt::white;subtitleBackground=Qt::black;subtitleOutlineColor=Qt::black;fg->setText(subtitleForeground.name());bg->setText(subtitleBackground.name());outlineColor->setText(subtitleOutlineColor.name());subtitleStyleChanged();});
  preparePopup(pop);smallthingz::myvid::fitSubtitleAppearancePanel(panel,videoHost,bar);
  placePopup(pop,controlAnchor(subButton));
  QA_ONLY(if(qEnvironmentVariableIsSet("MYVID_TEST_SUB_DIALOG"))QTimer::singleShot(100,pop,[=,this]{auto preview=sampleSubtitle->isVisible()?sampleSubtitle:liveSubtitle;if(!preview->isVisible()){QCoreApplication::exit(9);return;}pos->setValue(100);int before=preview->y();size->setValue(150);pos->setValue(65);if(preview->y()>=before){QCoreApplication::exit(9);return;}preview->grab().save(qEnvironmentVariable("MYVID_TEST_SUB_DIALOG"));style->setChecked(true);closeInline();showMenuPanel(subtitleMenu(),controlAnchor(subButton));if(!subtitleDelayControl){QCoreApplication::exit(9);return;}subtitleDelayControl->setValue(.2);closeInline();});)
 }
 void positionBar(){if(!bar||!visualExposed)return;updateTitle();bar->setGeometry(0,qMax(0,videoHost->height()-bar->sizeHint().height()),videoHost->width(),bar->sizeHint().height());bar->raise();for(auto popup:popupStack)if(popup)popup->raise();if(hints)hints->raiseTip();if(video)video->blurStrip(bar->isVisible()?bar->height():0,bar->isVisible());const int subPos=presentationModel.effectivePos(bar->isVisible(),bar->height(),videoHost->height());if(subPos>=0)cmd("set","sub-pos",QString::number(subPos));updateSample(false);placeOsd();refreshPopupBlur();}
 void resizeEvent(QResizeEvent* e)override{if(inlinePopup)closeInline();QMainWindow::resizeEvent(e);QTimer::singleShot(0,this,[this]{positionBar();});}
 void fullscreen(){bool enter=!isFullScreen();if(enter){setWindowState((windowState()&~Qt::WindowMinimized)|Qt::WindowFullScreen);showFullScreen();}else{setWindowState(windowState()&~Qt::WindowFullScreen);showNormal();}if(fullButton)fullButton->icon(enter?"restore":"full");reveal();positionBar();}
 void watchExposureWindow(){
  auto* native=windowHandle();
  if(exposureWindow!=native){
   if(exposureWindow)exposureWindow->removeEventFilter(this);
   exposureWindow=native;exposureKnown=false;
   if(native)native->installEventFilter(this);
  }
  if(native&&native->isExposed())exposureKnown=true;
 }
 void releaseOverlayGeometry(){
  if(video){video->blurPopups({},false);video->blurTooltip({});video->blurOsd({},false);video->blurStrip(0,false);}
 }
 void syncExposure(){
  watchExposureWindow();
  // Do not confuse startup/remap before the first genuine Expose event
  // with suspension; that would bypass initial presentation preroll.
  const bool allowed=isVisible()&&!isMinimized()&&(!exposureKnown||(exposureWindow&&exposureWindow->isExposed()));
  if(visualExposed==allowed){if(video)video->setSurfaceExposed(allowed);return;}
  visualExposed=allowed;
  if(video)video->setSurfaceExposed(allowed);
  else if(openingDisplay)my_video_expect(p,allowed);
  if(seek)seek->setPresentationEnabled(allowed);
  if(hints)hints->setPresentationEnabled(allowed);
  if(!allowed){
   hideTimer.stop();osdTimer.stop();cascadeTimer.stop();hoverCascade=nullptr;
   if(seekView().scrubbing)stopScrub(true);else scrubTimer.stop();
   controlPointerKnown=false;controlModel.hover(false);
   if(hints)hints->hideTip();
   if(osdLabel)osdLabel->hide();
   releaseOverlayGeometry();
   if(timer.isActive())timer.start(250); // backend/MPRIS only
  }else{
   if(artworkDeferred){artGeneration=0;artworkDeferred=false;}
   if(queueDirty){queueDirty=false;refreshQueue();}
   if(bar){positionBar();syncControlVisibility();}
   QTimer::singleShot(0,this,[this]{if(visualExposed){tick();refreshPopupBlur();}});
  }
 }
 void setVisible(bool visible)override{
  // A real Wayland hide relinquishes the xdg role (existing remap path).
  const bool retireSurface=!visible&&isVisible()&&QGuiApplication::platformName().startsWith("wayland");
  if(visible&&!isVisible())exposureKnown=false;
  QMainWindow::setVisible(visible);syncExposure();
  if(retireSurface)
   if(auto* native=windowHandle();native&&!native->isVisible())native->destroy();
 }
 void changeEvent(QEvent* e)override{
  QMainWindow::changeEvent(e);
  if(e->type()==QEvent::LanguageChange)lastCacheKind=-1;
  if(e->type()==QEvent::ApplicationFontChange||e->type()==QEvent::FontChange||e->type()==QEvent::StyleChange)clockLayoutReady=false;
  if(e->type()==QEvent::WindowStateChange){syncExposure();if(fullButton)fullButton->icon(isFullScreen()?"restore":"full");QTimer::singleShot(0,this,[this]{positionBar();});}
 }
 bool canHideControls(){
  uint8_t facts=(video?1:0)|(get("video-params/w").toInt()>0?2:0)|(get("vid")!="no"?4:0)
      |(!get("path").isEmpty()?8:0)|(get("idle-active")=="no"?16:0)
      |(get("cache-health")!="restart-required"?32:0)|(get("restart-state").isEmpty()?64:0);
  return controlModel.canHide(facts);
 }
 bool controlsHeld()const{
  // Only actual Qt interaction facts, never a released pending seek.
  return controlModel.held(seekView().scrubbing||seek->isSliderDown()||volume->isSliderDown()||
         inlinePopup||QApplication::activePopupWidget()||QApplication::activeModalWidget());
 }
 UiControlsModel::Action controlVisibility(UiControlsModel::Event event){
  const bool can=canHideControls(),hidden=bar->isHidden();
  return controlModel.visibility(event,can,hidden,can&&!hidden&&controlsHeld(),hideTimer.isActive());
 }
 void armControlsTimeout(){
  if(!visualExposed){hideTimer.stop();return;}
  if(controlVisibility(UiControlsModel::TimeoutReset)==UiControlsModel::Arm)hideTimer.start(UiControlsModel::hideMs());
  else hideTimer.stop();
 }
 void reveal(){
  if(!visualExposed)return;
  if(bar->isHidden()){
   bar->show();positionBar();
   controlModel.hover(controlPointerKnown&&bar->geometry().contains(lastControlPointer.toPoint()));
  }
  videoHost->unsetCursor();armControlsTimeout();
 }
 void syncControlVisibility(){
  switch(controlVisibility(UiControlsModel::Sync)){
   case UiControlsModel::Show:reveal();break;
   case UiControlsModel::Stop:hideTimer.stop();break;
   case UiControlsModel::Arm:hideTimer.start(UiControlsModel::hideMs());break;
   default:break;
  }
 }
 void setControlsHovered(bool hovered){
  if(controlModel.hover(hovered))armControlsTimeout();
 }
 void controlPointer(QWidget* widget,const QPointF &local,bool movement,bool activation){
  const QPointF point=widget->mapTo(videoHost,local);
  const bool moved=!controlPointerKnown||point!=lastControlPointer;
  lastControlPointer=point;controlPointerKnown=videoHost->rect().contains(point.toPoint());
  const bool overBar=controlPointerKnown&&!bar->isHidden()&&bar->geometry().contains(point.toPoint());
  setControlsHovered(overBar);
  if(UiControlsModel::pointer(controlPointerKnown,overBar,point.y()>=videoHost->height()/2.0,moved,movement,activation))reveal();
 }
 void autoHide(){
  switch(controlVisibility(UiControlsModel::Expired)){
   case UiControlsModel::Show:reveal();return;
   case UiControlsModel::Hide:break;
   default:hideTimer.stop();return;
  }
  if(hints)hints->hideTip();
  if(auto focus=QApplication::focusWidget();focus&&bar->isAncestorOf(focus)){
   if(video)video->setFocus();else videoHost->setFocus();
  }
  controlModel.hover(false);
  bar->hide();positionBar();if(isFullScreen())videoHost->setCursor(Qt::BlankCursor);
 }
 void filePanel(int kind){
  closeInline();reveal();
  auto dialog=new QFileDialog(this,kind==0?"Open media":kind==1?"Add audio tracks":"Add subtitle tracks",QSettings("myvid","myvid").value("lastDirectory",QDir::homePath()).toString());
  dialog->setAttribute(Qt::WA_DeleteOnClose);dialog->setFileMode(QFileDialog::ExistingFiles);dialog->setAcceptMode(QFileDialog::AcceptOpen);dialog->setWindowModality(Qt::WindowModal);
  if(kind==1)dialog->setNameFilter("Audio files (*.aac *.flac *.m4a *.mp3 *.ogg *.opus *.wav);;All files (*)");
  if(kind==2)dialog->setNameFilter("Subtitle files (*.srt *.ass *.ssa *.vtt *.sub *.sup);;All files (*)");
  connect(dialog,&QFileDialog::filesSelected,this,[this,kind,dialog](const QStringList& selected){if(selected.isEmpty())return;QSettings("myvid","myvid").setValue("lastDirectory",dialog->directory().absolutePath());if(!kind)openSources(media_sources::arguments(selected).values);else for(int i=0;i<selected.size();++i)cmd(kind==1?"audio-add":"sub-add",selected[i],i==0?"select":"auto");});
  dialog->open();
  QA_ONLY(if(qEnvironmentVariableIsSet("MYVID_TEST_FILE_PANEL"))QTimer::singleShot(200,dialog,[this,dialog]{if(!dialog->isWindow()||!dialog->isVisible()){QCoreApplication::exit(10);return;}dialog->grab().save(qEnvironmentVariable("MYVID_TEST_FILE_PANEL"));dialog->reject();});)
 }
 void files(){filePanel(0);}
 void addTracks(bool audio){filePanel(audio?1:2);}
 void addSub(){addTracks(false);}
 void setAudioDelay(int ms){presentationModel.setAudioDelay(ms);cmd("set","audio-delay",QString::number(presentationModel.audioDelay()/1000.0,'f',3));}
 void audioSettings(){
  const auto panel=smallthingz::myvid::makeAudioSettingsPanel(videoHost,presentationModel.audioDelay()/1000.0);
  connect(panel.delay,&QDoubleSpinBox::valueChanged,panel.popup,[=,this](double n){setAudioDelay(qRound(n*1000));smallthingz::myvid::updateAudioTimingHint(panel);});
  auto delay=panel.delay;connect(panel.reset,&QPushButton::clicked,delay,[delay]{delay->setValue(0);});
  placePopup(panel.popup,QCursor::pos());
 }
 std::array<QRect,2> visibleSubtitleFootprint()const{
  return {liveSubtitle&&liveSubtitle->isVisible()?liveSubtitle->geometry():QRect{},
          sampleSubtitle&&sampleSubtitle->isVisible()?sampleSubtitle->geometry():QRect{}};
 }
 void refreshSubtitleFootprint(const std::array<QRect,2>& before){
  if(before!=visibleSubtitleFootprint())refreshPopupBlur();
 }
 void updateLiveSubtitle(bool refreshOverlap=true){
  if(!liveSubtitle)return;
  const auto before=visibleSubtitleFootprint();
  const auto text=get("sub-text");
  const bool empty=text.isEmpty()&&get("sub-bitmap-active")!="yes";
  if(previewActive&&sampleSubtitle->isHidden()==empty)sampleSubtitle->setVisible(empty);
  if(text.isEmpty()){if(liveSubtitle->isVisible())liveSubtitle->hide();if(refreshOverlap)refreshSubtitleFootprint(before);return;}
  const auto oldFont=liveSubtitle->font();updateSubtitleFont(liveSubtitle);
  const int maxWidth=qMax(1,videoHost->width()-32);
  bool changed=false;
  if(liveSubtitle->font()!=oldFont)changed=true;
  if(liveSubtitle->text()!=text){liveSubtitle->setText(text);changed=true;}
  if(liveSubtitle->maximumWidth()!=maxWidth){liveSubtitle->setMaximumWidth(maxWidth);changed=true;}
  if(liveSubtitle->maximumHeight()!=qMax(1,videoHost->height()-8)){liveSubtitle->setMaximumHeight(qMax(1,videoHost->height()-8));changed=true;}
  if(changed||!liveSubtitle->isVisible())liveSubtitle->adjustSize();
  int bottom=videoHost->height()-(bar->isVisible()?bar->height():0)-8;
  const QPoint pos(qMax(0,(videoHost->width()-liveSubtitle->width())/2),qMax(0,qRound((bottom-liveSubtitle->height())*presentationModel.pos()/100.0)));
  if(liveSubtitle->pos()!=pos)liveSubtitle->move(pos);
  if(!liveSubtitle->isVisible()){
   liveSubtitle->show();liveSubtitle->raise();if(bar->isVisible())bar->raise();for(auto popup:popupStack)if(popup)popup->raise();if(osdHost&&osdHost->isVisible())osdHost->raise();if(hints)hints->raiseTip();
  }
  if(refreshOverlap)refreshSubtitleFootprint(before);
 }
 void updateSample(bool refreshOverlap=true){
  if(!sampleSubtitle)return;
  const auto before=visibleSubtitleFootprint();
  bool active=std::any_of(popupStack.begin(),popupStack.end(),[](const auto& popup){return popup&&popup->property("subtitleSettings").toBool();});
  previewActive=active;updateLiveSubtitle(false);const bool sample=active&&get("sub-text").isEmpty()&&get("sub-bitmap-active")!="yes";sampleSubtitle->setVisible(sample);if(!active){if(refreshOverlap)refreshSubtitleFootprint(before);return;}
  updateSubtitleFont(sampleSubtitle);
  sampleSubtitle->setWordWrap(true);sampleSubtitle->setMaximumWidth(qMax(1,videoHost->width()-32));sampleSubtitle->setMaximumHeight(qMax(1,videoHost->height()-8));
  sampleSubtitle->adjustSize();int bottom=videoHost->height()-(bar->isVisible()?bar->height():0)-8;
  int y=qMax(0,qRound((bottom-sampleSubtitle->height())*presentationModel.pos()/100.0));
  int center=videoHost->width()/2;if(inlinePopup&&inlinePopup->geometry().intersects(QRect(center-sampleSubtitle->width()/2,y,sampleSubtitle->width(),sampleSubtitle->height())))center=inlinePopup->x()/2;sampleSubtitle->move(qMax(0,center-sampleSubtitle->width()/2),y);sampleSubtitle->raise();if(bar->isVisible())bar->raise();for(auto popup:popupStack)if(popup)popup->raise();if(osdHost&&osdHost->isVisible())osdHost->raise();if(hints)hints->raiseTip();
  if(refreshOverlap)refreshSubtitleFootprint(before);
 }
 void setKeyboardMenuRow(QPushButton* next){if(keyboardMenuRow==next)return;if(keyboardMenuRow){keyboardMenuRow->setProperty("myvidKeyboardCurrent",false);keyboardMenuRow->update();}keyboardMenuRow=next;if(next){next->setProperty("myvidKeyboardCurrent",true);next->update();}}
 void clearCascade(){
  cascadeTimer.stop();hoverCascade=nullptr;
  if(activeCascade){activeCascade->setProperty("myvidCascadeOpen",false);activeCascade->setProperty("myvidCascadeLeft",false);activeCascade->update();}
  activeCascade=nullptr;
 }
 void closeTopPopup(){
  setKeyboardMenuRow(nullptr);if(hints)hints->hideTip();
  QPointer<QPushButton> source;
  if(!popupStack.isEmpty()){
   auto top=popupStack.takeLast();
   if(top&&top->property("myvidCascade").toBool()){source=activeCascade;clearCascade();}
   if(top)top->close();
  }
  inlinePopup=popupStack.isEmpty()?QPointer<QWidget>{}:popupStack.last();
  if(inlinePopup){inlinePopup->raise();if(source)source->setFocus(Qt::PopupFocusReason);else if(auto* first=inlinePopup->findChild<QPushButton*>())first->setFocus(Qt::PopupFocusReason);}
  updateSample(false);refreshPopupBlur();armControlsTimeout();
 }
 void closeInline(){
  clearCascade();subtitleDelayControl=nullptr;setKeyboardMenuRow(nullptr);if(hints)hints->hideTip();inlinePopup=nullptr;
  while(!popupStack.isEmpty()){auto popup=popupStack.takeLast();if(popup)popup->close();}
  updateSample(false);refreshPopupBlur();armControlsTimeout();
 }
 void preparePopup(QWidget* pop){
  if(pop->property("myvidPopupPolished").toBool())return;
  if(pop->parentWidget()!=videoHost||pop->isWindow())pop->setParent(videoHost,Qt::Widget);
  pop->setObjectName("frostPopup");pop->setAutoFillBackground(false);
  pop->setStyleSheet(smallthingz::myvid::frostPopupStyleSheet());
  pop->ensurePolished();
  pop->setAttribute(Qt::WA_StyledBackground,false);pop->setAttribute(Qt::WA_NoSystemBackground);
  pop->installEventFilter(this);
  for(auto child:pop->findChildren<QWidget*>())child->ensurePolished();
  for(auto button:pop->findChildren<QPushButton*>())button->setAttribute(Qt::WA_Hover);
  for(auto view:pop->findChildren<QAbstractItemView*>()){
   view->setAutoFillBackground(false);view->viewport()->setAutoFillBackground(false);view->viewport()->setAttribute(Qt::WA_StyledBackground,false);
   view->setMouseTracking(true);view->viewport()->setMouseTracking(true);view->viewport()->setAttribute(Qt::WA_Hover);
  }
  if(pop->layout())pop->layout()->activate();
  pop->setProperty("myvidPopupPolished",true);
 }
 void fitPopup(QWidget* pop){
  // The QWidget is a videoHost child; use the polished layout's real
  // natural size instead of a pre-style or top-level size hint.
  if(auto layout=pop->layout()){
   const QSize cap(qMax(1,videoHost->width()-8),qMax(1,videoHost->height()-8));
   // A retained search panel might already own an overflow viewport from a
   // previous smaller window. The outer layout deliberately ignores that
   // viewport's size hint; measuring it again would collapse the reopened
   // panel to its margins. Measure the original content, not the wrapper.
   if(auto* overflow=pop->findChild<QScrollArea*>("myvidOverflow",Qt::FindDirectChildrenOnly)){
    if(auto* content=overflow->widget()){
     content->ensurePolished();if(content->layout()){content->layout()->invalidate();content->layout()->activate();}
     const auto margins=layout->contentsMargins();
     const QSize frame(margins.left()+margins.right(),margins.top()+margins.bottom());
     QSize wanted=content->sizeHint().expandedTo(content->minimumSizeHint()).expandedTo(content->minimumSize())+frame;
     if(wanted.isValid())pop->resize(wanted.boundedTo(cap));
     layout->activate();
    }
   }else{
    layout->invalidate();layout->activate();
    const QSize minimum=layout->minimumSize(),wanted=layout->sizeHint().expandedTo(minimum);
    if(wanted.isValid()&&(minimum.width()>cap.width()||minimum.height()>cap.height())){
     // Keep panel identity, its signals, blur layer and child pointers.
     auto content=new QWidget;content->setObjectName("popupRows");content->setAutoFillBackground(false);
     content->setLayout(layout);
     auto scroll=new QScrollArea(pop);scroll->setObjectName("myvidOverflow");scroll->setFrameShape(QFrame::NoFrame);
     scroll->setWidgetResizable(true);scroll->setSizePolicy(QSizePolicy::Ignored,QSizePolicy::Ignored);scroll->viewport()->setObjectName("popupViewport");scroll->viewport()->setAutoFillBackground(false);
     scroll->setWidget(content);content->setAutoFillBackground(false);auto outer=new QVBoxLayout(pop);outer->setContentsMargins(0,0,0,0);outer->setSizeConstraint(QLayout::SetNoConstraint);outer->addWidget(scroll);
     pop->setMinimumSize(0,0);pop->resize(wanted.boundedTo(cap));outer->activate();
    }else if(wanted.isValid())pop->resize(wanted.boundedTo(cap));
   }
  }
 }
 void placePopup(QWidget* pop,QPoint anchor,bool nested=false,QWidget* cascadeParent=nullptr,QPushButton* cascadeSource=nullptr){
  if(!nested)closeInline();else if(popupStack.size()>=4)closeTopPopup();
  preparePopup(pop);
  fitPopup(pop);
  auto a=videoHost->mapFromGlobal(anchor);
  const int hostW=videoHost->width(),above=qMax(0,videoHost->height()-(bar->isVisible()?bar->height():0));
  const int hostH=pop->height()<=above?above:videoHost->height();
  if(cascadeParent&&cascadeSource){
   constexpr int gap=4;
   auto parent=cascadeParent->geometry();
   const bool left=hostW-parent.right()-1-gap<pop->width() && (parent.left()-gap>=pop->width() || parent.center().x()>hostW/2);
   // If the pointer opened the root near the center of a narrow viewport,
   // slide the pair together only as far as needed to keep both visible.
   int parentX=left?qMax(parent.x(),pop->width()+gap):qMin(parent.x(),hostW-parent.width()-pop->width()-gap);
   parentX=qBound(0,parentX,qMax(0,hostW-parent.width()));cascadeParent->move(parentX,parent.y());
   parent=cascadeParent->geometry();
   const int x=left?parent.x()-gap-pop->width():parent.right()+1+gap;
   const int y=qBound(0,cascadeSource->mapTo(videoHost,QPoint(0,0)).y()-6,qMax(0,hostH-pop->height()));
   pop->move(qBound(0,x,qMax(0,hostW-pop->width())),y);
   pop->setProperty("myvidCascade",true);activeCascade=cascadeSource;activeCascade->setProperty("myvidCascadeOpen",true);activeCascade->setProperty("myvidCascadeLeft",left);activeCascade->update();
  }else{
   pop->move(qBound(0,a.x()-pop->width()/2,qMax(0,hostW-pop->width())),qBound(0,qMin(a.y(),hostH)-pop->height()-8,qMax(0,videoHost->height()-pop->height())));
  }
  popupStack.append(pop);inlinePopup=pop;pop->show();pop->raise();updateSample(false);refreshPopupBlur();armControlsTimeout();
 }

 static QString trackLanguage(const QString& lang){
  const auto first=lang.section(QRegularExpression("[-_]"),0,0);
  if(first.compare("en",Qt::CaseInsensitive)==0||first.compare("eng",Qt::CaseInsensitive)==0)return tr("English");
  if(lang.isEmpty()||lang=="und")return {};
  const auto language=QLocale::codeToLanguage(first);
  return language==QLocale::AnyLanguage||language==QLocale::C?lang:QLocale::languageToString(language);
 }

 void tracks(QMenu* menu,const QString& type,const char* property){
  auto group=new QActionGroup(menu);group->setExclusive(true);
  auto current=get(property);auto off=menu->addAction(tr("Off"));off->setCheckable(true);off->setChecked(current=="no"||current.isEmpty());group->addAction(off);connect(off,&QAction::triggered,this,[=,this]{cmd("set",property,"no");});
  for(auto entry:tracksSnapshot){
   const auto obj=entry.toObject();auto read=[&](const QString& k){return obj.value(k).toVariant().toString();};if(read("type")!=type)continue;
   const auto id=read("id"),language=trackLanguage(read("lang")),codec=read("codec");auto label=read("title");
   if(label.isEmpty())label=language.isEmpty()?tr("Track %1").arg(id):language;
   else if(!language.isEmpty()&&!label.contains(language,Qt::CaseInsensitive))label+=" · "+language;
   if(!codec.isEmpty())label+=" · "+codec;
   if(obj.value("external").toBool())label+=" · "+tr("External");
   auto action=menu->addAction(label);action->setCheckable(true);action->setChecked(id==current);group->addAction(action);connect(action,&QAction::triggered,this,[=,this]{cmd("set",property,id);});
  }
 }
 QWidget* subtitleTimingRow(QWidget* parent){
  const auto visual=smallthingz::myvid::makeSubtitleTimingRow(parent,presentationModel.subDelay()/1000.0,
      {tr("Delay"),tr(" s"),tr("Subtitle delay in seconds"),tr("Positive delays subtitles; negative shows them earlier"),
       tr("Reset"),tr("Reset subtitle delay"),tr("Reset subtitle delay to zero")});
  auto row=visual.row;auto delay=visual.delay;
  connect(delay,&QDoubleSpinBox::valueChanged,row,[this](double value){setSubtitleDelay(qRound(value*1000),true);});
  connect(visual.reset,&QPushButton::clicked,row,[this,delay]{if(delay->value()!=0)delay->setValue(0);else setSubtitleDelay(0,true);});
  return row;
 }
 void showMenuPanel(QMenu* menu,QPoint anchor,QMenu* root=nullptr,QWidget* parentPanel=nullptr,QPushButton* source=nullptr){
  if(!root)root=menu;
  const bool nested=menu!=root;
  auto panel=smallthingz::myvid::makeMenuPanel(videoHost,nested);auto pop=panel.popup;
  for(auto action:menu->actions()){
   if(action->isSeparator()){smallthingz::myvid::appendMenuSeparator(panel);continue;}
   auto button=smallthingz::myvid::createMenuRow({action->icon(),action->text(),action->isCheckable()&&action->isChecked(),action->menu()!=nullptr,action->isEnabled(),action->property("myvidSymbol").toInt()});
   button->installEventFilter(this);
   smallthingz::myvid::appendMenuRow(panel,button,action->isCheckable(),action->isCheckable()?(action->isChecked()?tr("Selected"):tr("Not selected")):QString{});
   connect(button,&QPushButton::clicked,pop,[=,this]{
    if(!popupStack.contains(pop))return;
    if(action->menu()){
     if(activeCascade==button&&inlinePopup&&inlinePopup->property("myvidCascade").toBool())return;
     while(inlinePopup&&inlinePopup!=pop)closeTopPopup();
     if(inlinePopup==pop)showMenuPanel(action->menu(),button->mapToGlobal(QPoint(0,0)),root,pop,button);
     return;
    }
    closeInline();action->trigger();
   });
  }
  smallthingz::myvid::attachMenuScroll(panel);
  QWidget* timing=nullptr;
  if(menu->property("myvidSubtitleMenu").toBool()){timing=subtitleTimingRow(pop);panel.layout->addWidget(timing);}
  preparePopup(pop);smallthingz::myvid::fitMenuPanel(panel,timing,videoHost->width(),videoHost->height(),bar->isVisible()?bar->height():0);
  if(!nested){root->setParent(pop,Qt::Widget);root->hide();}
  placePopup(pop,anchor,nested,parentPanel,source);
  if(timing)subtitleDelayControl=timing->findChild<QDoubleSpinBox*>("subtitleDelayControl");
  if(!panel.choices.isEmpty())panel.choices.first()->setFocus(Qt::PopupFocusReason);
 }
 QMenu* subtitleMenu(){
  auto menu=new QMenu(this);menu->setProperty("myvidSubtitleMenu",true);tracks(menu,"sub","sid");menu->addSeparator();
  menu->addAction(QIcon::fromTheme("font-symbolic",QIcon::fromTheme("preferences-desktop-font")),tr("Subtitle appearance…"),this,[this]{subtitleSettings();});
  auto download=menu->addAction(tr("Download subtitles…"),this,[this]{subtitles();});
  download->setProperty("myvidSymbol",1);download->setEnabled(!get("path").isEmpty());
  menu->addAction(tr("Add subtitle file…"),this,[this]{addSub();})->setProperty("myvidSymbol",2);
  return menu;
 }
 QMenu* optionsMenu(){
  auto rootMenu=new QMenu(this);auto& menu=*rootMenu;auto action=[&](QMenu* m,QString label,QString shortcut,std::function<void()> f){auto a=m->addAction(label);if(!shortcut.isEmpty())a->setShortcut(QKeySequence(shortcut));connect(a,&QAction::triggered,this,f);return a;};
  auto audio=menu.addMenu(QIcon::fromTheme("audio-volume-high"),tr("Audio track"));tracks(audio,"audio","aid");audio->addSeparator();action(audio,tr("Add audio tracks…"),"",[this]{addTracks(true);});action(audio,tr("Audio timing…"),"",[this]{audioSettings();});
  auto vid=menu.addMenu(QIcon::fromTheme("video-x-generic"),tr("Video track"));tracks(vid,"video","vid");vid->addSeparator();action(vid,tr("Video adjustments…"),"",[this]{adjustments();});
  ambientAction(&menu);menu.addSeparator();action(&menu,tr("Close player"),"Q",[this]{close();});
  return rootMenu;
 }
 void speedMenu(){
  auto menu=new QMenu(this);auto group=new QActionGroup(menu);group->setExclusive(true);
  for(double rate:{0.5,0.8,1.0,1.2,1.5,2.0,2.2,2.5,3.0,4.0}){auto a=menu->addAction(QString::number(rate)+"×",this,[this,rate]{setSpeed(qRound(rate*10));});a->setCheckable(true);a->setChecked(qAbs(controlModel.speed()/10.0-rate)<0.01);group->addAction(a);}
  menu->addSeparator();menu->addAction(QIcon::fromTheme("preferences-system-symbolic",QIcon::fromTheme("preferences-system")),tr("Custom playback speed…"),this,[this]{speedSettings();});showMenuPanel(menu,controlAnchor(speedButton));
 }
 void contextMenu(QPoint pos){
  showMenuPanel(optionsMenu(),pos);
  QA_ONLY(if(qEnvironmentVariableIsSet("MYVID_TEST_MENU"))QTimer::singleShot(150,this,[this]{if(inlinePopup){inlinePopup->grab().save(qEnvironmentVariable("MYVID_TEST_MENU"));closeInline();}});)

 }
 bool eventFilter(QObject* o,QEvent* e)override{
  if(o==exposureWindow.data()){
   if(e->type()==QEvent::Expose){
    exposureKnown=true;
    if(!exposurePosted){exposurePosted=true;QTimer::singleShot(0,this,[this]{exposurePosted=false;syncExposure();});}
   }
   return QMainWindow::eventFilter(o,e);
  }
  if(o==videoHost||o==preparedVideo){
   const auto type=e->type();
   if(type==QEvent::DragEnter||type==QEvent::DragMove||type==QEvent::Drop){
    mediaDrop(static_cast<QDropEvent*>(e),type);return true;
   }
   if(type==QEvent::DragLeave){forgetMediaDrag();e->accept();return true;}
  }
  if(e->type()==QEvent::Paint&&o->property("myvidPopupPolished").toBool()){
   if(auto panel=qobject_cast<QWidget*>(o)){
    // Draw just the rounded panel. A generic QWidget style background can
    // fill the whole rectangular child before its rounded border is drawn.
    QPainter painter(panel);painter.setRenderHint(QPainter::Antialiasing);
    frostPanel(painter,panel->rect(),frostPalette(),panel->property("myvidTintOverlap").value<QRegion>());
    return true;
   }
  }
  if(inlinePopup&&o->property("myvidMenuRow").toBool()){
   if(e->type()==QEvent::MouseMove||e->type()==QEvent::MouseButtonPress)setKeyboardMenuRow(nullptr);
   if(auto row=qobject_cast<QPushButton*>(o)){
    if(e->type()==QEvent::Enter&&row->property("myvidSubmenu").toBool()&&row!=activeCascade){hoverCascade=row;cascadeTimer.start(140);}
    else if(e->type()==QEvent::Leave&&hoverCascade==row){cascadeTimer.stop();hoverCascade=nullptr;}
   }
  }
  if(inlinePopup&&e->type()==QEvent::KeyPress){
   auto row=qobject_cast<QPushButton*>(o);
   if(row&&row->property("myvidMenuRow").toBool()&&inlinePopup->isAncestorOf(row)){
    const auto key=static_cast<QKeyEvent*>(e);
    const auto code=key->key();
    if(code==Qt::Key_Escape||(code==Qt::Key_Left&&inlinePopup->property("myvidCascade").toBool())){closeTopPopup();return true;}
    if(code==Qt::Key_Right&&row->property("myvidSubmenu").toBool()){row->click();return true;}
    if(code==Qt::Key_Up||code==Qt::Key_Down||code==Qt::Key_Home||code==Qt::Key_End||code==Qt::Key_Tab||code==Qt::Key_Backtab){
     QList<QPushButton*> enabled;
     for(auto candidate:inlinePopup->findChildren<QPushButton*>())
      if(candidate->property("myvidMenuRow").toBool()&&candidate->isEnabled()&&candidate->isVisible())enabled.append(candidate);
     if(!enabled.isEmpty()){
      const int i=enabled.indexOf(row),size=enabled.size();
      const int step=code==Qt::Key_Up||code==Qt::Key_Backtab||(code==Qt::Key_Tab&&key->modifiers()&Qt::ShiftModifier)?-1:1;
      auto next=enabled[code==Qt::Key_Home?0:code==Qt::Key_End?size-1:(i+size+step)%size];
      setKeyboardMenuRow(next);next->setFocus(step<0?Qt::BacktabFocusReason:Qt::TabFocusReason);
      for(auto parent=next->parentWidget();parent;parent=parent->parentWidget())
       if(auto scroll=qobject_cast<QScrollArea*>(parent)){scroll->ensureWidgetVisible(next,0,2);break;}
     }
     return true;
    }
   }
  }
  if(seekView().scrubbing&&((o==seek&&e->type()==QEvent::UngrabMouse)||(o==this&&e->type()==QEvent::WindowDeactivate)))
   stopScrub(true);
  if(inlinePopup&&(o==video||o==videoHost)&&e->type()==QEvent::MouseButtonPress)closeInline();
  const auto controlWidget=qobject_cast<QWidget*>(o);
  const bool onControls=controlWidget&&(controlWidget==bar||bar->isAncestorOf(controlWidget));
  if(o==video||o==videoHost||onControls){
   const auto type=e->type();
   if(type==QEvent::MouseMove||type==QEvent::MouseButtonPress||type==QEvent::MouseButtonRelease||type==QEvent::MouseButtonDblClick){
    auto mouse=static_cast<QMouseEvent*>(e);const bool right=mouse->button()==Qt::RightButton||mouse->buttons().testFlag(Qt::RightButton);
    controlPointer(controlWidget,mouse->position(),type==QEvent::MouseMove&&!right,type!=QEvent::MouseMove&&!right);
   }else if(type==QEvent::Enter){
    // A visible bar receives Enter even with no subsequent mouse move.
    // Conversely entering the bare video cannot reveal a hidden bar.
    if(auto* enter=dynamic_cast<QEnterEvent*>(e))
     controlPointer(controlWidget,enter->position(),false,false);
   }else if(type==QEvent::Leave&&(o==bar||o==videoHost)){
    controlPointerKnown=false;setControlsHovered(false);
   }else if(onControls&&type==QEvent::KeyPress)reveal();
  }
  if(o==this&&e->type()==QEvent::WindowDeactivate){controlPointerKnown=false;setControlsHovered(false);controlModel.alt(false,true,false);}
  const bool volumeReceiver=o==video||o==videoHost||o==volume||o==bar||o==this;
  if(e->type()==QEvent::Wheel){
   auto* w=static_cast<QWheelEvent*>(e);
   QA_ONLY(if(nativeScrollProbe&&o==nativeScrollProbe.data())nativeScrollWire+=w->angleDelta().y();)
   // Qt scroll areas may ignore a wheel at either bound. Let native nested
   // scrolling consume it first, but never let an unhandled panel wheel
   // bubble onto the video's physical volume accumulator.
   for(const auto& panel:popupStack)if(panel&&panel->isVisible()&&
      (o==panel.data()||(volumeReceiver&&panel->rect().contains(panel->mapFromGlobal(w->globalPosition().toPoint()))))){
    w->accept();return true;
   }
  }
  if(e->type()==QEvent::Wheel&&volumeReceiver){
   reveal();auto w=static_cast<QWheelEvent*>(e);
   const bool physical=PhysicalWheelScale::physicalEvent(w);
   const int factor=physicalWheel.multiplier(w);
   QA_ONLY(if(wheelTesting)testWheelAngle+=w->angleDelta().y();)
   if(!factor){physicalWheel.defer(w->angleDelta().y());w->accept();return true;}
   // A new vertical smooth stream supersedes unresolved startup physical
   // input even before its first whole percent. Horizontal/zero packets and
   // events fenced above belong to no new volume transaction.
   if(!physical&&(w->angleDelta().y()!=0||(w->angleDelta().isNull()&&w->pixelDelta().y()!=0)))physicalWheel.cancelDeferred();
   if(w->phase()==Qt::ScrollBegin)controlModel.resetWheel();
   const int delta=controlModel.wheel(w->angleDelta().y(),w->pixelDelta().y(),w->angleDelta().isNull(),factor,physical);
   if(delta)changeVolume(volume->value()+delta,true);
   if(w->phase()==Qt::ScrollEnd)controlModel.resetWheel();
   // Explicit accept prevents propagation/reprocessing by the parent.
   w->accept();return true;
  }
  if((o==video||o==videoHost||o==this||o==detailed)&&(e->type()==QEvent::KeyPress||e->type()==QEvent::KeyRelease)){
   auto k=static_cast<QKeyEvent*>(e);
   const auto action=controlModel.alt(k->key()==Qt::Key_Alt,e->type()==QEvent::KeyPress,k->isAutoRepeat());
   if(action){if(action==2)toggleMenus();return true;}
  }
  if(e->type()==QEvent::MouseButtonDblClick){
   const auto* mouse=static_cast<QMouseEvent*>(e);
   for(const auto& panel:popupStack)if(panel&&panel->isVisible()&&(o==panel.data()||
      ((o==video||o==videoHost)&&panel->rect().contains(panel->mapFromGlobal(mouse->globalPosition().toPoint()))))){
    e->accept();return true;
   }
  }
  if(e->type()==QEvent::MouseButtonDblClick&&o==bar&&static_cast<QMouseEvent*>(e)->button()==Qt::LeftButton){
   const auto at=static_cast<QMouseEvent*>(e)->position().toPoint();
   // A button/slider/text field that ignored its own double click must
   // not accidentally make the entire player fullscreen.
   bool interactive=false;
   for(auto* child=bar->childAt(at);child&&child!=bar;child=child->parentWidget())
    if(qobject_cast<QAbstractButton*>(child)||qobject_cast<QAbstractSlider*>(child)||qobject_cast<QLineEdit*>(child)){interactive=true;break;}
   if(!interactive)fullscreen();
   e->accept();return true;
  }
  if(o==video||o==videoHost){
   if(e->type()==QEvent::KeyPress&&handleKey(static_cast<QKeyEvent*>(e))){if(isVisible())reveal();return true;}

   if(e->type()==QEvent::MouseButtonRelease&&static_cast<QMouseEvent*>(e)->button()==Qt::RightButton){contextMenu(static_cast<QMouseEvent*>(e)->globalPosition().toPoint());return true;}
   if(e->type()==QEvent::MouseButtonDblClick&&static_cast<QMouseEvent*>(e)->button()==Qt::LeftButton){togglePause();e->accept();return true;}
   if(e->type()==QEvent::ContextMenu){auto c=static_cast<QContextMenuEvent*>(e);if(c->reason()!=QContextMenuEvent::Mouse)contextMenu(c->globalPos());return true;}
  }
  return QMainWindow::eventFilter(o,e);
 }
 void keyPressEvent(QKeyEvent* e)override{if(handleKey(e)){if(isVisible())reveal();e->accept();}else QMainWindow::keyPressEvent(e);}
 void prepareVideo(){
  if(preparedVideo||QA_ENV_SET("MYVID_HEADLESS_TEST"))return;
  // Only the video host needs a new native rendering surface. Its
  // containing raster top-level (and xdg_toplevel role) must remain.
  // Keep all controls, subtitles and popups in the same GL-composited
  // child rather than creating a native surface per overlay.
  videoHost->setAttribute(Qt::WA_DontCreateNativeAncestors);
  // The native child covers its parent. An opaque-region hint would let
  // some Wayland compositors suppress the parent's frame callback; Qt
  // then marks the parent and all subsurfaces unexposed and stalls
  // playback. Request alpha before creating the child's native handle.
  // The presentation shader still paints the entire child opaquely.
  videoHost->setAttribute(Qt::WA_TranslucentBackground);
  videoHost->setAttribute(Qt::WA_NativeWindow);
  preparedVideo=new Video(p,videoHost);
  preparedVideo->setSurfaceExposed(false);
  preparedVideo->setAmbient(ambient);
  preparedVideo->setMouseTracking(true);preparedVideo->setAcceptDrops(true);
  preparedVideo->installEventFilter(this);
  preparedVideo->hide();
  videoHost->layout()->addWidget(preparedVideo);
 }
 void cancelOpeningDisplay(){
  if(auto events=std::exchange(openingDisplay,nullptr)){
   events->setEnabled(false);
   events->deleteLater();
  }
 }
 void activateVideo(){
  if(video)return;
  cancelOpeningDisplay();
  prepareVideo();
  video=preparedVideo;
  if(video)video->setSurfaceExposed(visualExposed);
 }
 void finishRemoteSurface(){
  activateVideo();
  if(!video){my_video_expect(p,false);return;}
  video->show();positionBar();bar->raise();
  if(!QApplication::activePopupWidget()&&!QApplication::activeModalWidget())video->setFocus();
 }
 // HTTP dispatch is already running. Give the raster controls one UI
 // update to paint and take input before native GL setup. A display wake
 // bypasses that grace period, so fast streams need not wait for a timer.
 bool postRemoteSurface(const QString& source){
  if(video||source.startsWith('/'))return false;
  if(openingDisplay)return true;
  const int fd=my_display_fd(p);
  if(fd<0)return false;
  auto* events=openingDisplay=new QSocketNotifier(fd,QSocketNotifier::Read,this);
  connect(events,&QSocketNotifier::activated,this,[this,events]{
   if(openingDisplay!=events)return;
   // Invalidation and first-frame publication share this pipe. An old
   // wake must not start GL while the new origin is still opening.
   my_display_drain(p);
   if(my_video_frame_waiting(p))finishRemoteSurface();
  });
  QTimer::singleShot(50,events,[this,events]{
   if(openingDisplay==events)finishRemoteSurface();
  });
  reveal();positionBar();bar->raise();
  return true;
 }
 void primeSubtitleViewport(){
  if(!visualExposed||!videoHost->isVisible())return;
  const int w=qRound(videoHost->width()*videoHost->devicePixelRatioF()),h=qRound(videoHost->height()*videoHost->devicePixelRatioF());
  if(w>0&&h>0)my_video_subtitle_viewport(p,unsigned(w),unsigned(h));
 }
 bool openSources(const QStringList& sources,bool forward=false){
  if(sources.isEmpty())return false;
  // First idle video may need demand before the actor receives Open.
  // Otherwise the existing surface owns its own exposure/demand state.
  const bool headless=QA_ENV_SET("MYVID_HEADLESS_TEST");
  const bool arm=!headless&&!video;
  if(arm){primeSubtitleViewport();my_video_expect(p,visualExposed&&videoHost->isVisible());}
  if(dispatchSources(p,sources,forward,false)!=0){if(arm&&!openingDisplay)my_video_expect(p,false);return false;}
  // Only a successful admission can discard the current UI transaction.
  discardSubtitleSearch();
  physicalWheel.cancelDeferred();setStatus(tr("Opening…"));
  my_ui_seek_stop_state(seekModel,0);
  stopScrub(false);
  my_ui_seek_requested(seekModel,0,0,0);if(video)video->endSeekFrame();
  if(headless||postRemoteSurface(sources.front()))return true;
  activateVideo();
  if(!video){my_video_expect(p,false);return true;}
  video->setAmbient(ambient);
  video->setNoVideo(false);video->clearVideo();video->show();reveal();positionBar();bar->raise();video->setFocus();return true;
 }
 void open(const QString& s,bool forward=false){openSources(media_sources::arguments({s}).values,forward);}
 bool enqueueSources(const QStringList& sources,bool forward=false){
  if(sources.isEmpty())return false;
  const bool headless=QA_ENV_SET("MYVID_HEADLESS_TEST");
  if(!headless&&!video){primeSubtitleViewport();my_video_expect(p,visualExposed&&videoHost->isVisible());}
  if(dispatchSources(p,sources,forward,true)!=0){
   if(!headless&&!video&&!openingDisplay)my_video_expect(p,false);
   return false;
  }
  my_ui_seek_stop_state(seekModel,0);
  // Never clear, remap, reset a seek, or recreate the current renderer.
  // An idle player still needs its first video surface.
  if(!headless&&!video){
   if(openingDisplay||postRemoteSurface(sources.front()))return true;
   activateVideo();
   if(video){video->setAmbient(ambient);video->show();positionBar();bar->raise();}
   else my_video_expect(p,false);
  }
  if(video)video->setFocus();
  reveal();return true;
 }
 void enqueue(const QString& s,bool forward=false){enqueueSources(media_sources::arguments({s}).values,forward);}
 // Headless private compositor fixtures do not provide a native clipboard
 // seat. The guarded queue regression supplies an in-memory MIME source
 // only for the duration of its actual shortcut dispatch.
 QA_ONLY(const QMimeData* selftestClipboard=nullptr;)
 const QMimeData* clipboardData()const{return QA_ONLY(selftestClipboard?selftestClipboard:)QApplication::clipboard()->mimeData();}
 void pasteClipboard(){
  const auto sources=clipboardSources(clipboardData());
  if(sources.isEmpty()){showOsd(tr("No media URLs in clipboard"));return;}
  enqueueSources(sources);
 }
 void paste(){
  auto* mime=clipboardData();const auto sources=media_sources::fromMime(mime,false);
  const auto panel=smallthingz::myvid::makePasteQueuePanel(videoHost,sources.empty()?(mime&&!mime->hasFormat(QStringLiteral("text/uri-list"))?mime->text():QString{}):sources.editorText());
  auto pop=panel.popup;auto text=panel.text;auto forward=panel.forward;
  connect(panel.buttons,&QDialogButtonBox::accepted,pop,[=,this]{const auto sources=media_sources::editor(text->toPlainText());if(sources.empty()){showOsd(tr("No valid media URLs"));return;}bool f=forward->isChecked();closeInline();enqueueSources(sources.values,f);});
  connect(panel.buttons,&QDialogButtonBox::rejected,pop,[this]{closeInline();});placePopup(pop,controlAnchor(moreButton));text->setFocus();
 }
 void refreshQueue(){
  if(!queueList)return;
  smallthingz::myvid::populateQueue(queueList,playlistSnapshot.size(),tr(" (ZIP CRC pending)"),[this](qsizetype i){
   const auto obj=playlistSnapshot.at(i).toObject();
   return smallthingz::myvid::QueueVisualRow{obj.value("title").toString(),obj.value("filename").toString(),obj.value("provisional").toBool()};
  });
  queueList->setCurrentRow(get("playlist-pos").toInt());
 }
 void queue(){
  if(inlinePopup&&inlinePopup->property("queue").toBool()){closeInline();return;}
  const auto panel=smallthingz::myvid::makeQueuePanel(videoHost);auto pop=panel.popup;auto list=panel.list;
  queueList=list;refreshQueue();
  connect(list,&QListWidget::itemClicked,pop,[this,list](QListWidgetItem* item){cmd("playlist-play-index",QString::number(list->row(item)),item->data(Qt::UserRole).toString());closeInline();});placePopup(pop,controlAnchor(queueButton));
 }
 void adjustments(){
  if(effectPopup){closeInline();return;}
  const auto panel=smallthingz::myvid::makeEffectsPanel(videoHost);auto pop=panel.popup;effectPopup=pop;
  for(uint8_t i=0;i<5;++i){const auto k=effectKeys[i];
   auto label=QString(k);label[0]=label[0].toUpper();
   const auto row=smallthingz::myvid::addEffectRow(panel,label,presentationModel.effect(i,get(k).toInt()));
   connect(row.slider,&QSlider::valueChanged,pop,[this,i](int n){if(presentationModel.setEffect(i,n))effectTimer.start();});
  }
  placePopup(pop,controlAnchor(moreButton));
 }

 void discardSubtitleSearch(){
  if(!subtitleSearchPanel)return;
  auto panel=subtitleSearchPanel;subtitleSearchPanel=nullptr;subtitleSearchSerial=0;subtitleSearchPath.clear();
  if(std::any_of(popupStack.begin(),popupStack.end(),[&](const auto& p){return p==panel;}))closeInline();
  if(panel)panel->deleteLater();
 }
 void subtitles(){
  const auto original=get("path");const auto sourceSerial=loadedSerial();
  // Deferred queue entries already have a serial, but no attachment target.
  if(original.isEmpty())return;
  if(subtitleSearchPanel&&(subtitleSearchSerial!=sourceSerial||subtitleSearchPath!=original))discardSubtitleSearch();
  if(subtitleSearchPanel){if(inlinePopup!=subtitleSearchPanel)placePopup(subtitleSearchPanel,controlAnchor(subButton));return;}
  const auto source=get("subtitle-source"),display=get("media-title");
  const auto defaults=QJsonDocument::fromJson(take(my_sub_defaults(source.toUtf8().constData(),display.toUtf8().constData(),get("media-title-is-metadata")=="yes")).toUtf8()).object();
  const auto panel=smallthingz::myvid::makeSubtitleSearchPanel(videoHost,
      {defaults.value("title").toString(),defaults.value("season").isDouble()?QString::number(defaults.value("season").toInt()):QString(),
       defaults.value("episode").isDouble()?QString::number(defaults.value("episode").toInt()):QString()},
      {tr("Download subtitles"),tr("Movie or episode title"),tr("Hearing-impaired only"),tr("Include movie hash"),
       tr("Hash unavailable for streamed media"),tr("en, fr, pt-br (blank: all)"),
       tr("Title"),tr("Movie hash"),tr("Languages"),tr("Season"),tr("Episode"),tr("Search"),tr("Download selected"),tr("Optional Sign In"),tr("Previous"),tr("Next"),tr("Page 1")});
  auto pop=panel.popup;subtitleSearchPanel=pop;subtitleSearchSerial=sourceSerial;subtitleSearchPath=original;
  // Closing this panel hides one session, including its explicitly searched
  // results. Source changes destroy it and any stale response cannot attach.
  auto query=panel.query,lang=panel.lang,season=panel.season,episode=panel.episode,hash=panel.hash;
  auto hi=panel.hi,includeHash=panel.includeHash;
  auto search=panel.search,download=panel.download,account=panel.account,previous=panel.previous,next=panel.next;
  auto results=panel.results;auto message=panel.message,pageLabel=panel.pageLabel;
  search->setIcon(QIcon::fromTheme("edit-find-symbolic",QIcon::fromTheme("edit-find")));
  message->setTextFormat(Qt::PlainText);
  // Preserve the shared list's natural width when it is hidden. The form
  // stays aligned across searches and retains room for the read-only hash.
  if(auto* column=qobject_cast<QVBoxLayout*>(pop->layout()))column->addStrut(results->sizeHint().width());
  QA_ONLY(next->setObjectName("subtitleNextPage");)
  // No empty list or inactive navigation before the first search. Keep the
  // shared controls alive so a hidden session can finish without reopening.
  auto present=[=,this](bool pages,bool searching=false){
   // Keep the list in place while paging to avoid moving the active button.
   const bool rows=results->count()>0||(searching&&!results->isHidden());
   results->setVisible(rows);download->setVisible(rows);
   previous->setVisible(pages);pageLabel->setVisible(pages);next->setVisible(pages);
   message->setVisible(!message->text().isEmpty());
   if(inlinePopup!=pop)return;
   fitPopup(pop);
   pop->move(qBound(0,pop->x(),qMax(0,videoHost->width()-pop->width())),
             qBound(0,pop->y(),qMax(0,videoHost->height()-pop->height())));
   refreshPopupBlur();
  };
  present(false);
  auto watcher=new QFutureWatcher<QString>(pop),down=new QFutureWatcher<QString>(pop);
  const std::shared_ptr<void> session(my_ui_sub_new(original.toUtf8().constData(),sourceSerial),my_ui_sub_drop);
  auto current=[this,sourceSerial,original]{return loadedSerial()==sourceSerial&&get("path")==original;};
  auto canSearch=[=]{return current()&&(!query->text().trimmed().isEmpty()||(includeHash->isChecked()&&!hash->text().isEmpty()));};
  // One request at a time. Editing cancels its UI result immediately. Only
  // an explicit new Search queues a replacement, and another edit drops it.
  struct SearchState {bool pending=false,obsolete=false,queued=false;};
  auto state=std::make_shared<SearchState>();
  auto busy=[=](bool running){
   pop->setProperty("myvidSubtitleBusy",running);
   const bool downloading=running&&!state->pending;
   for(auto field:QList<QWidget*>{query,lang,season,episode,hi})field->setEnabled(!downloading);
   includeHash->setEnabled(!downloading&&!hash->text().isEmpty());
   search->setEnabled((!running||(state->obsolete&&!state->queued))&&canSearch());
  };
  busy(false);
  // Hash only a real local media file in a worker; no remote I/O or URL-derived hash.
  if(!original.isEmpty()&&!original.startsWith("http://")&&!original.startsWith("https://")){
   hash->setPlaceholderText(tr("Computing local file hash…"));auto hashing=new QFutureWatcher<QString>(pop);
   connect(hashing,&QFutureWatcher<QString>::finished,pop,[=]{if(current()){hash->setText(hashing->result());hash->setPlaceholderText(tr("Hash unavailable for this file"));busy(pop->property("myvidSubtitleBusy").toBool());}hashing->deleteLater();});
   hashing->setFuture(QtConcurrent::run([original]{
    QA_ONLY(if(qEnvironmentVariable("MYVID_ISOLATED_TEST")=="1"&&qEnvironmentVariable("MYVID_SUBTITLE_SEARCH_TEST")=="1")QThread::msleep(350);)
    return take(my_sub_hash(original.toUtf8().constData()));
   }));
  }
  connect(account,&QPushButton::clicked,pop,[this]{
   auto a=new QWidget(videoHost,Qt::Widget);a->setAttribute(Qt::WA_DeleteOnClose);auto fields=new QFormLayout(a);auto key=new QLineEdit;auto user=new QLineEdit;auto password=new QLineEdit;key->setEchoMode(QLineEdit::Password);password->setEchoMode(QLineEdit::Password);fields->addRow("MyVid application key",key);fields->addRow("Username (optional)",user);fields->addRow("Password",password);auto note=new QLabel("Search and limited downloads need only a registered MyVid application key. Sign in for your own download allowance. Enter a key only to override the private configuration for this session.");note->setWordWrap(true);fields->addRow(note);auto sign=new QPushButton("Apply / Sign in");fields->addRow(sign);auto login=new QFutureWatcher<QString>(a);
   connect(sign,&QPushButton::clicked,a,[=]{sign->setEnabled(false);note->setText("Connecting...");auto k=key->text(),u=user->text(),pw=password->text();password->clear();key->clear();login->setFuture(QtConcurrent::run([=]{return take(my_sub_configure(k.toUtf8().constData(),u.toUtf8().constData(),pw.toUtf8().constData()));}));});
   connect(login,&QFutureWatcher<QString>::finished,a,[=,this]{sign->setEnabled(true);auto v=QJsonDocument::fromJson(login->result().toUtf8()).object();if(v.contains("error"))note->setText(v.value("error").toString());else subtitles();});placePopup(a,controlAnchor(subButton));
  });
  auto changed=[=]{
   if(state->pending){state->obsolete=true;state->queued=false;}
   else if(pop->property("myvidSubtitleBusy").toBool())return;
   search->setEnabled(canSearch());
   if(results->isHidden()&&message->isHidden()&&pageLabel->isHidden())return;
   results->clear();previous->setEnabled(false);next->setEnabled(false);download->setEnabled(false);
   message->clear();present(false);
  };
  for(auto field:{query,lang,season,episode})connect(field,&QLineEdit::textChanged,pop,[=]{changed();});
  connect(hi,&QCheckBox::toggled,pop,[=]{changed();});connect(includeHash,&QCheckBox::toggled,pop,[=]{changed();});
  auto runSearch=[=](int offset){
   if(!canSearch())return;
   if(state->pending&&state->obsolete&&offset==0){
    state->queued=true;search->setEnabled(false);message->setText(tr("Searching…"));present(false);return;
   }
   if(pop->property("myvidSubtitleBusy").toBool())return;
   const auto requested=uint32_t(my_ui_sub_search(session.get(),offset));if(!requested)return;
   state->pending=true;busy(true);download->setEnabled(false);previous->setEnabled(false);next->setEnabled(false);results->clear();message->setText(tr("Searching…"));present(!pageLabel->isHidden(),true);
   auto q=query->text(),mh=includeHash->isChecked()?hash->text():QString(),la=lang->text(),s=season->text(),e=episode->text();bool h=hi->isChecked();
   // Isolated self-test only: exercise the actual retained Qt panel and
   // download action against a deterministic result, never a live provider.
#ifdef MYVID_QA
   const bool fixture=qEnvironmentVariable("MYVID_ISOLATED_TEST")=="1"&&pop->property("myvidSearchFixture").toBool();
   if(fixture){
    pop->setProperty("fixtureRequests",pop->property("fixtureRequests").toInt()+1);pop->setProperty("fixtureQuery",q);pop->setProperty("fixtureHash",mh);
    QJsonArray rows;for(int i=0;i<50;++i){
     const QJsonObject file{{"file_id",424242+i},{"file_name",QString("Fixture subtitle %1.srt").arg(i)}};
     const QJsonObject attrs{{"language","en"},{"files",QJsonArray{file}}};
     rows.append(QJsonObject{{"attributes",attrs}});
    }
    const auto reply=QString::fromUtf8(QJsonDocument(QJsonObject{{"data",rows},{"total_pages",mh.isEmpty()?2:1},{"total_count",mh.isEmpty()?100:50}}).toJson(QJsonDocument::Compact));
    watcher->setFuture(QtConcurrent::run([reply]{return reply;}));
   }else
#endif
   watcher->setFuture(QtConcurrent::run([=]{return take(my_sub_search(q.toUtf8().constData(),mh.toUtf8().constData(),la.toUtf8().constData(),s.toUtf8().constData(),e.toUtf8().constData(),h,requested));}));
  };
  connect(search,&QPushButton::clicked,pop,[=]{runSearch(0);});connect(previous,&QPushButton::clicked,pop,[=]{runSearch(-1);});connect(next,&QPushButton::clicked,pop,[=]{runSearch(1);});connect(query,&QLineEdit::returnPressed,pop,[=]{runSearch(0);});
  connect(watcher,&QFutureWatcher<QString>::finished,pop,[=]{
    if(!current())return;
    const auto completed=std::exchange(*state,SearchState{});
    busy(false);
    if(completed.obsolete){
     // Complete the Rust session without parsing or accepting stale IDs.
     take(my_ui_sub_results(session.get(),"{}"));
     if(completed.queued)runSearch(0);
     return;
    }
    auto obj=QJsonDocument::fromJson(take(my_ui_sub_results(session.get(),watcher->result().toUtf8().constData())).toUtf8()).object();
    message->setText(obj.value("error").toString());pageLabel->setText(QString("Page %1 / %2").arg(obj.value("page").toInt()).arg(obj.value("max_page").toInt()));previous->setEnabled(obj.value("previous").toBool());next->setEnabled(obj.value("next").toBool());
    for(auto v:obj.value("rows").toArray()){const auto row=v.toObject();auto label=QString("%1%2%3 | %4").arg(row.value("exact").toBool()?"Exact match · ":"",row.value("language").toString(),row.value("impaired").toBool()?" · SDH":"",row.value("name").toString());auto item=new QListWidgetItem(label,results);item->setData(Qt::UserRole,QString::number(row.value("id").toInteger()));item->setToolTip(QString("%1 downloads · %2").arg(row.value("count").toInteger()).arg(row.value("release").toString()));}
    if(results->count()){results->setCurrentRow(0);download->setEnabled(true);if(message->text().isEmpty())message->setText(QString("%1 results").arg(obj.value("total_count").toInteger(results->count())));}
    else if(message->text().isEmpty())message->setText(tr("No results"));
    present(previous->isEnabled()||next->isEnabled());
  });
  auto downloadSelected=[=]{
   if(!current()||!results->currentItem()||pop->property("myvidSubtitleBusy").toBool())return;
   auto id=results->currentItem()->data(Qt::UserRole).toString();if(!my_ui_sub_download(session.get(),id.toLongLong()))return;
   busy(true);download->setEnabled(false);previous->setEnabled(false);next->setEnabled(false);message->setText(tr("Preparing subtitle…"));present(!pageLabel->isHidden());
   down->setFuture(QtConcurrent::run([=]{return take(my_sub_download(id.toUtf8().constData()));}));
  };
  connect(download,&QPushButton::clicked,pop,downloadSelected);
  connect(results,&QListWidget::itemDoubleClicked,pop,[=](QListWidgetItem* item){if(item){results->setCurrentItem(item);downloadSelected();}});
  connect(down,&QFutureWatcher<QString>::finished,pop,[=,this]{
   if(!current())return;busy(false);download->setEnabled(results->currentItem()!=nullptr);
   const auto outcome=my_ui_sub_downloaded(session.get(),get("path").toUtf8().constData(),loadedSerial());previous->setEnabled(outcome&2);next->setEnabled(outcome&4);
   auto obj=QJsonDocument::fromJson(down->result().toUtf8()).object();auto file=obj.value("path").toString();
   if(!file.isEmpty()&&(outcome&8)&&my_sub_attach(p,file.toUtf8().constData(),sourceSerial)==0)message->setText(tr("Subtitle ready; selecting…"));
   else message->setText(file.isEmpty()?obj.value("error").toString():tr("Subtitle ready; media changed"));
   present(previous->isEnabled()||next->isEnabled());
  });
  // Explicit Search only. Opening, reopening or computing the hash does not
  // send a provider request or consume a download allowance.
  placePopup(pop,controlAnchor(subButton));
 }
 static QString stamp(double t){
  const int n=qMax(0,int(t));char text[40];
  const int len=n>=3600?std::snprintf(text,sizeof(text),"%d:%02d:%02d",n/3600,n/60%60,n%60):std::snprintf(text,sizeof(text),"%d:%02d",n/60,n%60);
  return QString::fromLatin1(text,len);
 }
 static QString timelineStamp(double t,double duration){
  if(duration>0&&duration<60){
   const auto ms=qMax(qint64(0),qRound64(t*1000.0));char text[40];
   const int len=std::snprintf(text,sizeof(text),"%lld:%02lld.%03lld",static_cast<long long>(ms/60000),static_cast<long long>(ms/1000%60),static_cast<long long>(ms%1000));
   return QString::fromLatin1(text,len);
  }
  return stamp(t);
 }
 void finishTick(){
  if(mediaBus)mediaBus->publish();
  const auto ui=seekView();
  const bool dormant=idleUiEvents&&get("ui-dormant")=="yes"&&!ui.requestedTicket&&!ui.scrubbing;
  if(dormant)timer.stop();
  else{const int interval=visualExposed?50:250;if(!timer.isActive()||timer.interval()!=interval)timer.start(interval);}
  if(std::exchange(tickPending,false))QTimer::singleShot(0,this,[this]{tick();});
 }
 void tick(){
  if(ticking){tickPending=true;return;}
  QScopedValueRollback<bool> guard(ticking,true);
  const auto previousSid=get("sid"),previousAid=get("aid"),previousVid=get("vid");
  const auto previous=properties.invalidateView();
  const auto transfer=my_ui_snapshot_read(p,snapshotReader,tracksRevision,playlistRevision);
  if(!transfer.valid)properties.restoreView(previous);
  const auto msg=transfer.valid?QString::fromUtf8(transfer.text+transfer.statusOffset,qsizetype(transfer.statusLen)):QString();
  if(transfer.valid){
   properties.update(transfer);controlModel.snapshot();
   if(subtitleSearchPanel&&subtitleSearchPath!=get("path"))discardSubtitleSearch();
   const auto snapshot=transfer.listLen?QJsonDocument::fromJson(
      QByteArray::fromRawData(transfer.lists,qsizetype(transfer.listLen))).object():QJsonObject{};
   if(auto tracks=snapshot.value("tracks");tracks.isArray()){
    tracksSnapshot=tracks.toArray();tracksRevision=uint64_t(snapshot.value("tracks_revision").toInteger());
   }
   if(auto list=snapshot.value("playlist");list.isArray()){
    playlistSnapshot=list.toArray();playlistRevision=uint64_t(snapshot.value("playlist_revision").toInteger());if(visualExposed)refreshQueue();else queueDirty=true;
   }
   const auto serial=quint64(transfer.serial);
   if(visualExposed&&serial&&serial==loadedSerial()){
    auto announce=[&](const char* key,const QString& previous,auto name){
      const auto current=get(key);if(previous.isEmpty()||current.isEmpty()||current==previous)return;
      QString text=current=="no"?tr("Off"):current;
      for(auto item:tracksSnapshot){const auto t=item.toObject();const auto type=QString(key)=="sid"?"sub":QString(key)=="aid"?"audio":"video";
       if(t["type"]==type&&t["id"].toVariant().toString()==current){const auto label=t["title"].toString(),lang=t["lang"].toString();if(!label.isEmpty())text=label;else if(!lang.isEmpty())text=lang;break;}}
      showOsd(name()+": "+text);
    };
    announce("sid",previousSid,[this]{return tr("Subtitles");});announce("aid",previousAid,[this]{return tr("Audio");});announce("vid",previousVid,[this]{return tr("Video");});
   }
   if(serial&&serial!=loadedSerial()){discardSubtitleSearch();physicalWheel.cancelDeferred();const bool recovery=get("restart-state")=="scanning";clearOsd();stopScrub(false);my_ui_seek_source(seekModel,serial);if(video)video->endSeekFrame();QA_ONLY(lastSeekOutcome.clear();)seek->setFrameRate(0);seek->setCacheWindow(0,0);seek->setCurrentPacket(0,0,0);seek->setPositionSeconds(recovery?get("time-pos").toDouble():0);reveal();my_loaded(p);if(video)video->resetAmbient();if(!recovery){setSubtitleDelay(0);setAudioDelay(0);}cmd("set","sub-scale",QString::number(presentationModel.scale()));presentationModel.resetPos();positionBar();}
  }
  if(seekView().requestedTicket){
   const auto ticket=get("seek-ticket").toULongLong();
   const auto targetEpoch=get("seek-frame-epoch").toULongLong();
   // Audio-only demux seeks also have a presentation generation, but
   // no frame PTS receipt. In particular, disabling video can settle a
   // pending seek before this tick has retired the former GL renderer.
   const bool needsSwap=video&&video->expectsSeekSwap()&&targetEpoch&&!get("seek-frame-pts").isEmpty()&&get("seek-outcome")=="presented";
   const auto result=my_ui_seek_settle(seekModel,ticket,get("seek-pending")!="no",needsSwap,video&&video->presentedEpoch()==targetEpoch,seekNow());
   if(result){QA_ONLY(lastSeekOutcome=result==1?get("seek-outcome"):result==2?"superseded":"unobserved-swap";)if(video)video->endSeekFrame();}
  }
  refreshMedia();
  if(video){
   video->setPlaybackDemand(get("idle-active")!="yes"&&get("pause")!="yes"&&get("playback-eof")!="yes"&&get("video-params/w").toInt()>0);
   video->setNoVideo((seekView().explicitStop&&get("idle-active")=="yes")||
       (!get("path").isEmpty()&&get("vid")=="no"&&get("video-params/w").toInt()==0));
  }
  if(!visualExposed){if(video)video->retireHiddenStillIfReady();finishTick();return;}
  if(video&&!seekView().requestedTicket&&get("seek-pending")!="yes"&&(get("pause")=="yes"||get("playback-eof")=="yes")){
   double pts=0;
   if(video->takeLostStill(pts))cmd("seek",QString::number(pts,'f',9),"absolute+exact");
  }
  syncControlVisibility();updateLiveSubtitle();
  const auto title=get("media-title");
  if(captionSource!=title){captionSource=title;const auto name=QGuiApplication::applicationDisplayName();setWindowTitle(title.isEmpty()?name:title+QStringLiteral(" / ")+name);}
  if(bar->isVisible())updateTitle();
  const double pos=get("time-pos").toDouble(),dur=get("duration").toDouble();
  seek->setDuration(dur);
  seek->setFrameRate(get("video-frame-snap-fps").toDouble(),get("video-frame-timebase").toDouble());
  const auto ui=seekView();
  if(!ui.scrubbing&&!ui.requestedTicket)seek->setPlaybackSample(pos,get("pause")!="yes"&&get("idle-active")!="yes"&&get("playback-eof")!="yes",get("speed").toDouble());
  if(bar->isVisible()){
   updateTimes(ui.scrubbing?seek->secondsForSlider(seek->sliderPosition()):ui.requestedTicket?ui.requestedPosition:pos,dur);
  }
  play->icon(controlModel.project(UiControlsModel::Pause,get("pause")=="yes",seekNow())||get("idle-active")=="yes"?"play":"pause");
  mute->icon(controlModel.project(UiControlsModel::Mute,get("mute")=="yes",seekNow())?"mute":"volume");
  const auto cacheMode=get("cache-kind"),healthText=get("cache-health"),restartText=get("restart-state");
  const auto mode=cacheMode=="ram"?UiPresentationModel::Ram:cacheMode=="adaptive"?UiPresentationModel::Adaptive:cacheMode=="zip-temp"?UiPresentationModel::Zip:cacheMode=="direct"?UiPresentationModel::Direct:UiPresentationModel::NoCache;
  const auto health=healthText=="retrying"?UiPresentationModel::Retrying:healthText=="restart-required"?UiPresentationModel::RestartRequired:UiPresentationModel::Healthy;
  const auto restart=restartText=="scanning"?UiPresentationModel::Scanning:restartText=="failed"?UiPresentationModel::Failed:UiPresentationModel::None;
  QString cacheState,cacheSummary;
  static constexpr const char* starts[]={"cache-time-start-0","cache-time-start-1","cache-time-start-2","cache-time-start-3","cache-time-start-4","cache-time-start-5","cache-time-start-6","cache-time-start-7"};
  static constexpr const char* ends[]={"cache-time-end-0","cache-time-end-1","cache-time-end-2","cache-time-end-3","cache-time-end-4","cache-time-end-5","cache-time-end-6","cache-time-end-7"};
  std::array<QPair<double,double>,8> ranges{};int used=0;
  const int mapCount=mode==UiPresentationModel::Ram?qBound(0,get("cache-time-count").toInt(),8):0;
  for(int i=0;i<mapCount;++i){bool a=false,b=false;const double lo=get(starts[i]).toDouble(&a),hi=get(ends[i]).toDouble(&b);
   if(a&&b&&std::isfinite(lo)&&std::isfinite(hi)&&lo>=0&&hi>lo&&hi<=dur)ranges[used++]={lo,hi};}
  const bool stale=get("cache-sample-stale")=="yes",estimated=get("cache-time-kind")!="complete";
  const auto cache=UiPresentationModel::cacheKind(mode,health,restart,get("path").startsWith("http"),used>0);
  seek->setCacheRanges(ranges,used,estimated,stale);
  const auto present=get("cache-media-packet-retained");bool packetStart=false,packetEnd=false;
  const double ps=get("cache-media-packet-start").toDouble(&packetStart),pe=get("cache-media-packet-end").toDouble(&packetEnd);
  seek->setCurrentPacket(ps,pe,packetStart&&packetEnd&&pe>ps?(present=="yes"?1:present=="no"?2:0):0);
  const int cacheKey=cache|(stale?16:0)|(estimated?32:0);
  if(lastCacheKind==cacheKey)cacheState=lastCacheState;else switch(cache){
   case 1:cacheState=stale?tr("Cache sample delayed"):estimated?tr("RAM cache (mapped timeline)"):tr("RAM cache");break;case 2:cacheState=tr("RAM cache; timeline location unknown");break;
   case 3:cacheState=tr("Adaptive stream");break;case 4:cacheState=tr("Extracted archive");break;
   case 5:cacheState=tr("Direct stream");break;case 6:cacheState=tr("Reconnecting…");break;
   case 7:cacheState=tr("Restart required");break;case 8:cacheState=tr("Restoring stream…");break;
   default:break;
  }
  lastCacheKind=cacheKey;
  if(mode==UiPresentationModel::Ram&&!get("cache-retained-backward-bytes").isEmpty()){
   const auto back=get("cache-retained-backward-bytes"),ahead=get("cache-retained-ahead-bytes");const QLocale locale;
   if(back!=cacheBack||ahead!=cacheAhead||locale!=cacheLocale){cacheBack=back;cacheAhead=ahead;cacheLocale=locale;cacheSummaryText=tr("%1 behind · %2 ahead").arg(locale.formattedDataSize(back.toLongLong()),locale.formattedDataSize(ahead.toLongLong()));}cacheSummary=cacheSummaryText;
  }
  seek->setCacheHint(cacheState);
  const auto colorWarning=video&&video->colorAdjustmentsUnavailable()?tr("Color adjustments unavailable"):QString();
  if(lastCacheState!=cacheState||lastCacheSummary!=cacheSummary||lastColorWarning!=colorWarning){
   lastCacheState=cacheState;lastCacheSummary=cacheSummary;lastColorWarning=colorWarning;QStringList rows;if(!colorWarning.isEmpty())rows<<colorWarning;if(!cacheState.isEmpty())rows<<cacheState;if(!cacheSummary.isEmpty())rows<<cacheSummary;
   status->setToolTip(rows.join('\n'));
  }
  {const int value=controlModel.project(UiControlsModel::Volume,int(get("volume").toDouble()),seekNow());if(volume->value()!=value){QSignalBlocker b(volume);volume->setValue(value);volume->setToolTip(QString("Volume: %1%").arg(volume->value()));}}
  const auto statusView=UiPresentationModel::status(health,restart,
      (!msg.isEmpty()?1:0)|(get("archive-crc-pending")=="yes"?2:0)|(ui.scrubTicket?4:0)|(ui.requestedTicket?8:0)|(!colorWarning.isEmpty()?16:0));
  const bool canRestart=statusView.can_restart;
  if(restartButton->isHidden()==canRestart){restartButton->setVisible(canRestart);placeOsd();}
  QString state;
  switch(statusView.kind){
   case 1:state=tr("Redownloading to %1…").arg(timelineStamp(pos,dur));break;
   case 2:state=tr("Connection failed · restart available");break;case 3:state=tr("Reconnecting…");break;
   case 4:state=msg;break;case 5:state=tr("ZIP preview · CRC pending");break;
   case 6:state=QStringLiteral("Previewing…");break;case 7:state=QStringLiteral("Seeking…");break;
   case 8:state=colorWarning;break;default:break;
  }
  if(lastRate!=controlModel.speed()){lastRate=controlModel.speed();const auto rateText=QString::number(controlModel.speed()/10.0,'f',1)+"×";if(speedButton->text()!=rateText)speedButton->setText(rateText);}
  const int width=qMax(96,qMin(640,videoHost->width()-40-(canRestart?restartButton->sizeHint().width()+8:0)));const auto f=status->font();
  if(statusSource!=state||statusWidth!=width||statusFont!=f){statusSource=state;statusWidth=width;statusFont=f;status->setMaximumWidth(width);status->setAccessibleDescription(state);statusBrief=state.simplified();if(statusBrief.size()>360)statusBrief=statusBrief.left(359)+QStringLiteral("…");}
  if(status->text()!=statusBrief)setStatus(statusBrief);
  finishTick();
 }

public:
 Window(void* p):p(p){
  // The ordinary controls are still painted into the root's shared raster
  // backing store once videoHost becomes a native GL child. Request an
  // actual premultiplied-alpha backing store before the xdg surface exists:
  // an RGB32 root otherwise gives Qt's RHI compositor the wrong blend mode
  // for the transparent hole and darkens all frosted controls. The full
  // videoHost paints opaque black at idle; this is not a translucent UI.
  setAttribute(Qt::WA_TranslucentBackground);
  setWindowTitle(QGuiApplication::applicationDisplayName());resize(960,600);auto root=new QWidget;auto layout=new QVBoxLayout(root);layout->setContentsMargins(0,0,0,0);layout->setSpacing(0);ambient=QSettings("myvid","myvid").value("ambient",true).toBool();cmd("set","sub-use-margins",ambient?"no":"yes");videoHost=new QWidget;videoHost->setObjectName("videoHost");videoHost->setStyleSheet("QWidget#videoHost{background:black}");auto videoLayout=new QVBoxLayout(videoHost);videoLayout->setContentsMargins(0,0,0,0);videoHost->setMinimumSize(320,180);videoHost->setFocusPolicy(Qt::StrongFocus);layout->addWidget(videoHost,1);sampleSubtitle=new SubtitleLabel(videoHost);sampleSubtitle->setText(tr("Sample subtitle"));sampleSubtitle->hide();liveSubtitle=new SubtitleLabel(videoHost);liveSubtitle->hide();seek=new Timeline;
  const auto chrome=smallthingz::myvid::makeTransportChrome(videoHost,seek,{tr("Ready to play"),tr("Toggle total / remaining time"),tr("Playback speed")});
  bar=chrome.layout.bar;metaHost=chrome.layout.metaHost;metaRow=chrome.layout.metaRow;titleLabel=chrome.layout.titleLabel;
  leftControls=chrome.layout.leftControls;rightControls=chrome.layout.rightControls;audioControls=chrome.layout.audioControls;auxControls=chrome.layout.auxControls;
  extraHost=chrome.layout.extraHost;controlRow=chrome.layout.controlRow;rightGroup=chrome.layout.rightGroup;extraRow=chrome.layout.extraRow;
  time=chrome.time;endTime=chrome.endTime;speedButton=chrome.speedButton;play=chrome.playButton;mute=chrome.muteButton;volume=chrome.volume;
  queueButton=chrome.queueButton;subButton=chrome.subtitleButton;fullButton=chrome.fullscreenButton;moreButton=chrome.moreButton;
  connect(titleLabel,&QPushButton::clicked,this,[this]{mediaInfo();});
  const auto overlay=smallthingz::myvid::makeStatusOverlayChrome(videoHost,tr("Restart stream"),tr("Download the stream again from the beginning to the current media position"));
  osdHost=overlay.host;status=overlay.status;restartButton=overlay.restart;osdLabel=overlay.osd;
  connect(restartButton,&QPushButton::clicked,this,[this]{if(my_restart(this->p)==0){restartButton->hide();setStatus(tr("Restarting stream…"));}});
  connect(endTime,&QPushButton::clicked,this,[this]{presentationModel.setRemaining(!presentationModel.remaining());updateTimes(seek->displayedSeconds(),get("duration").toDouble());if(!QA_ENV_SET("MYVID_TEST_NO_PREFS"))QSettings("myvid","myvid").setValue("remainingTime",presentationModel.remaining());});
  updateTimes(0.,0.);hints=new FrostHints(videoHost,this,[this](QRect r){if(video)video->blurTooltip(r);refreshPopupBlur();});seek->hint=[this](QWidget* w,QPoint p,const QString& t){hints->showTip(w,p,t);};
  connect(chrome.openButton,&QAbstractButton::clicked,this,[this]{files();});
  connect(chrome.previousButton,&QAbstractButton::clicked,this,[this]{cmd("playlist-prev","force");});
  connect(play,&QAbstractButton::clicked,this,[this]{togglePause();});
  connect(chrome.nextButton,&QAbstractButton::clicked,this,[this]{cmd("playlist-next","force");});
  connect(speedButton,&QPushButton::clicked,this,[this]{speedMenu();});
  connect(mute,&QAbstractButton::clicked,this,[this]{toggleMute();});
  volume->installEventFilter(this);bar->installEventFilter(this);
  connect(queueButton,&QAbstractButton::clicked,this,[this]{queue();});
  connect(subButton,&QAbstractButton::clicked,this,[this]{showMenuPanel(subtitleMenu(),controlAnchor(subButton));});
  connect(fullButton,&QAbstractButton::clicked,this,[this]{fullscreen();});
  connect(moreButton,&QAbstractButton::clicked,this,[this]{contextMenu(controlAnchor(moreButton));});
  cascadeTimer.setSingleShot(true);connect(&cascadeTimer,&QTimer::timeout,this,[this]{auto row=hoverCascade;hoverCascade=nullptr;if(row&&row->isVisible()&&row->underMouse()&&row!=activeCascade)row->click();});
  osdTimer.setSingleShot(true);connect(&osdTimer,&QTimer::timeout,this,[this]{clearOsd();});
  if(!QA_ENV_SET("MYVID_TEST_NO_PREFS")){QSettings prefs("myvid","myvid");presentationModel.setRemaining(prefs.value("remainingTime",false).toBool());subtitleFamily=prefs.value("subtitleFamily").toString();subtitleForeground=QColor(prefs.value("subtitleForeground","#ffffff").toString());subtitleBackground=QColor(prefs.value("subtitleBackground","#000000").toString());subtitleBgAlpha=qBound(0,prefs.value("subtitleBgAlpha",0).toInt(),255);subtitleOutlineColor=QColor(prefs.value("subtitleOutlineColor","#000000").toString());bool outlineOk=false;const double outline=prefs.value("subtitleOutlineWidth",1.5).toDouble(&outlineOk);subtitleOutlineWidth=outlineOk&&std::isfinite(outline)?qBound(0.,outline,5.):1.5;subtitleBold=prefs.value("subtitleBold",true).toBool();subtitleItalic=prefs.value("subtitleItalic",false).toBool();}
  if(!subtitleForeground.isValid())subtitleForeground=Qt::white;if(!subtitleBackground.isValid())subtitleBackground=Qt::black;if(!subtitleOutlineColor.isValid())subtitleOutlineColor=Qt::black;
  applySubtitleStyle(sampleSubtitle);applySubtitleStyle(liveSubtitle);subtitlePrefsTimer.setSingleShot(true);connect(&subtitlePrefsTimer,&QTimer::timeout,this,[this]{persistSubtitlePrefs();});
  effectTimer.setSingleShot(true);effectTimer.setInterval(16);connect(&effectTimer,&QTimer::timeout,this,[this]{const auto batch=presentationModel.drainEffects();for(uint8_t i=0;i<5;++i)if(batch.mask&(1u<<i))cmd("set",effectKeys[i],QString::number(batch.values[i]));});setCentralWidget(root);bar->show();QTimer::singleShot(0,this,[this]{positionBar();});videoHost->setMouseTracking(true);hideTimer.setSingleShot(true);hideTimer.setTimerType(Qt::PreciseTimer);connect(&hideTimer,&QTimer::timeout,this,[this]{autoHide();});
  bar->setMouseTracking(true);for(auto child:bar->findChildren<QWidget*>()){child->setMouseTracking(true);child->installEventFilter(this);}
  scrubTimer.setSingleShot(true);
  connect(&scrubTimer,&QTimer::timeout,this,[this]{offerScrub();});
  seek->installEventFilter(this);
  connect(seek,&QSlider::sliderPressed,this,[this]{
   if(!loadedSerial()||get("duration").toDouble()<=0)return;
   my_ui_seek_begin(seekModel,loadedSerial(),video&&video->hasCurrentSwap()?video->presentedPts():get("time-pos").toDouble());
  });
  connect(seek,&QSlider::sliderMoved,this,[this](int position){moveScrub(position);});
  connect(seek,&QSlider::sliderReleased,this,[this]{
   const auto ui=seekView();if(!ui.scrubbing)return;
   const auto position=seek->sliderPosition();const auto origin=ui.scrubOrigin;
   const bool offered=ui.scrubTicket!=0,same=ui.scrubSerial==loadedSerial();
   stopScrub(false);
   if(same&&!cmd("seek",QString::number(seek->seekSecondsForSlider(position),'f',9),"absolute+exact")&&offered)
    cmd("seek",QString::number(origin,'f',6),"absolute+exact");
  });
  connect(seek,&QSlider::actionTriggered,this,[this](int action){
   if(!seekView().scrubbing&&action!=QAbstractSlider::SliderMove)cmd("seek",QString::number(seek->seekSecondsForSlider(seek->sliderPosition()),'f',9),"absolute+exact");
  });
  physicalWheel.resolved=[this](int angle,int factor){const int delta=controlModel.wheel(angle,0,false,factor,true);if(delta)changeVolume(volume->value()+delta,true);};
  connect(volume,&QSlider::valueChanged,this,[this](int n){changeVolume(n);});
  controlPrefsTimer.setSingleShot(true);connect(&controlPrefsTimer,&QTimer::timeout,this,[this]{persistControlPrefs();});
  if(controlPrefsEnabled()){
   QSettings prefs("myvid","myvid");controlModel.initPrefs(prefs.value("speed",10).toInt(),prefs.value("volume",100).toInt());
   presentationModel.setPos(prefs.value("subtitlePosition",100).toInt());presentationModel.setScale(prefs.value("subtitleScale",0.85).toDouble());
  }else controlModel.initPrefs(10,100);
  {const auto prefs=controlModel.prefs();QSignalBlocker b(volume);volume->setValue(prefs.volume);volume->setToolTip(tr("Volume: %1%").arg(prefs.volume));
   // Command FIFO initializes the desired global controls before any open.
   sendVolume(prefs.volume);sendSpeed(prefs.speed);speedButton->setText(requestedSpeed+"×");}
  cmd("set","sub-scale",QString::number(presentationModel.scale()));setupMenus();videoHost->setAcceptDrops(true);videoHost->installEventFilter(this);installEventFilter(this);if(detailed)detailed->installEventFilter(this);
  speedTimer.setSingleShot(true);connect(&speedTimer,&QTimer::timeout,this,[this]{const auto action=controlModel.retry(get("speed").toDouble());if(action){sendSpeed(controlModel.speed());if(action==2)speedTimer.start(180);}});for(auto k:{"brightness","contrast","gamma","hue","aid","audio-codec","audio-delay","audio-pitch-correction","duration","hwdec-current","idle-active","media-title","mute","path","pause","playlist-count","playlist-pos","saturation","sid","speed","sub-ass-override","sub-delay","sub-pos","sub-scale","sub-text","sub-bitmap-active","time-pos","track-list/count","vid","video-out-params/aspect","video-out-params/h","video-out-params/w","video-params/w","volume"}){properties.set(QString::fromLatin1(k),{});}setAcceptDrops(true);connect(&timer,&QTimer::timeout,this,[this]{tick();});
  if(const auto fd=my_idle_ui_fd(p);fd>=0){
   idleUiEvents=new QSocketNotifier(fd,QSocketNotifier::Read,this);
   connect(idleUiEvents,&QSocketNotifier::activated,this,[this]{my_idle_ui_drain(this->p);tick();});
  }
  timer.start(50);videoHost->setFocus();
  if(!QA_ENV_SET("MYVID_HEADLESS_TEST"))QTimer::singleShot(0,this,[this]{mediaBus=new MediaBus([this](const char* k){
   if(qstrcmp(k,"volume")==0)return requestedVolume;
   if(qstrcmp(k,"speed")==0)return requestedSpeed;
   return !visualExposed&&qstrcmp(k,"time-pos")==0?take(my_prop(this->p,k)):get(k);},[this](const char* a,QString b,QString c){if(QByteArray(a)=="set"&&b=="speed"){setSpeed(qRound(c.toDouble()*10));return;}if(QByteArray(a)=="set"&&b=="volume"){changeVolume(qRound(c.toDouble()));return;}cmd(a,b,c);},[this]{return loadedSerial();},[this](quint64 serial,qlonglong micros){cmd("seek",QString::number(double(micros)/1000000.0,'f',6),"absolute+exact",serial);},[this]{showNormal();raise();activateWindow();},[this]{close();},this);
   mediaBus->enqueue=[this](const QStringList& urls){
    const auto sources=media_sources::remoteArguments(urls);
    return sources.empty()?-1:enqueueSources(sources.values)?0:-2;
   };
   mediaBus->openUri=[this](const QString& raw){
    media_sources::Sources source;
    if(!media_sources::uri(source,raw,true))return -1;
    return openSources(source.values)?0:-2;
   };
#ifdef MYVID_QA
   mediaBus->diagnostics=[this]{QVariantMap out;
    if(qEnvironmentVariableIsSet("MYVID_TEST_FIRST_PASTE")&&qEnvironmentVariableIsSet("MYVID_ISOLATED_TEST")){
     out.insert("first-paste-prepared-idle",!preparedVideo&&!video&&!videoHost->windowHandle());
     out.insert("first-paste-queue-count",get("playlist-count"));
    }
    for(auto k:{"cache-health","cache-cursor-bytes","cache-window-start-bytes","cache-window-end-bytes","restart-state","time-pos","speed","pause","hwdec-current","video-fps","decoded-video-frames","gpu-decoded-video-frames","dequeued-video-frames","dropped-video-frames","late-video-frames","fifo-overwrite-video-frames","video-read-max-us","video-read-total-us","played-audio-frames","cache-retained-ahead-bytes","rebuffer-events","rebuffer-wall-ms","playback-eof","seek-count","seek-ticket","seek-pending","seek-target","seek-outcome","cache-retained-backward-bytes","cache-strong-validator","cache-range-verified","cache-source-length-bytes"})out.insert(QString::fromLatin1(k),get(k));
    out.insert("last-seek-ms",seekView().lastMs);out.insert("last-seek-outcome",lastSeekOutcome);out.insert("serial",qulonglong(loadedSerial()));out.insert("unique-paints",qulonglong(video?video->presentedFrames():0));out.insert("unique-swaps",qulonglong(video?video->actualSwaps():0));out.insert("last-frame-pts",video?video->presentedPts():0.0);out.insert("max-unique-swap-gap-ms",video?video->maximumUniqueSwapGapMs():0.0);return out;
   };
   mediaBus->memoryDiagnostics=[this]{
    QVariantMap out=video?video->memoryMetrics():preparedVideo?preparedVideo->memoryMetrics():QVariantMap{};
    auto put=[&](const char* key,qulonglong value){out.insert(QString::fromLatin1(key),QVariant::fromValue(value));};
    if(!video&&!preparedVideo)put("video_widget_created",0);
    // On-demand only: no lock wait, actor wake, allocation query or GL work.
    video_memory::CoreMemory core{};
    const bool abiOk=my_video_memory_stats(this->p,&core,sizeof(core));
    put("core_memory_abi_ok",abiOk);
    put("actor_memory_snapshot_known",core.actor_snapshot_known);
    put("decoder_present",core.decoder_present);
    put("coded_raster_known",core.coded_known);
    put("coded_raster_width",core.coded_width);put("coded_raster_height",core.coded_height);
    const auto& frame=core.last_frame;
    // Explicit stable numeric backend enum (unknown/software/CUDA/VAAPI).
    // A raw hardware-format code can be known without its data layout.
    put("backend_reported",frame.backend);
    put("decoder_last_frame_known",frame.known);
    put("decoder_last_frame_width",frame.width);put("decoder_last_frame_height",frame.height);
    put("decoder_last_frame_backend",frame.backend);
    put("decoder_last_frame_format_code_known",frame.format_known);
    put("decoder_last_frame_format_code",frame.format);
    put("decoder_last_frame_data_layout_known",video_memory::dataLayoutKnown(frame));
    put("decoder_last_frame_component_depth",frame.component_depth);
    put("decoder_pitch_known",video_memory::pitchKnown(frame));
    put("decoder_last_frame_pitch0_bytes",frame.pitch0);put("decoder_last_frame_pitch1_bytes",frame.pitch1);
    put("decoder_last_frame_pitch2_bytes",frame.pitch2);put("decoder_last_frame_pitch3_bytes",frame.pitch3);
    const auto& codecPool=core.codec_pool;
    put("codec_public_pool_shape_known",codecPool.shape_known);
    put("codec_public_pool_width",codecPool.width);put("codec_public_pool_height",codecPool.height);
    put("codec_public_pool_configured_initial_count_known",codecPool.initial_count_known);
    put("codec_public_pool_configured_initial_count",codecPool.initial_count);
    const auto& outputPool=frame.output_pool;
    put("last_frame_output_pool_shape_known",outputPool.shape_known);
    put("last_frame_output_pool_width",outputPool.width);put("last_frame_output_pool_height",outputPool.height);
    put("last_frame_output_pool_configured_initial_count_known",outputPool.initial_count_known);
    put("last_frame_output_pool_configured_initial_count",outputPool.initial_count);
    put("last_frame_public_pool_relation",frame.pool_relation);
    put("actor_next_frame_count",core.actor_next_count);
    put("actor_deferred_compressed_packet_count",core.actor_compressed_count);
    put("actor_deferred_compressed_packet_bytes",core.actor_compressed_bytes);
    // Occupancy sampled independently now, not an atomic match to the
    // actor's last publication. Configured capacity may be two even when
    // hidden parking admits only one retained frame.
    put("presentation_queue_count_known",core.presentation_queue_known);
    put("presentation_queue_count",core.presentation_queue_count);
    put("presentation_queue_configured_capacity",core.presentation_queue_limit);
    put("presentation_queue_hidden_park_capacity",1);
    // Public FFmpeg configuration is NOT allocated pool/DPB count, nor
    // does it measure private driver memory or any hidden decoder queue.
    put("decoder_pool_known",0);put("decoder_pool_allocated_count_known",0);
    put("decoder_queue_count_known",0);put("decoder_dpb_count_known",0);
    put("driver_total_bytes_known",0);
    return out;
   };
#endif
   });
 }
 ~Window()override{if(subtitlePrefsTimer.isActive())persistSubtitlePrefs();if(exposureWindow)exposureWindow->removeEventFilter(this);persistControlPrefs();timer.stop();if(idleUiEvents)idleUiEvents->setEnabled(false);if(hints){hints->hideTip();delete hints;hints=nullptr;}if(preparedVideo)preparedVideo->retire();my_ui_seek_drop(seekModel);properties.invalidateView();my_ui_snapshot_drop(snapshotReader);}
 const QMimeData* dragMime=nullptr;bool dragValid=false;
 void forgetMediaDrag(){dragMime=nullptr;dragValid=false;}
 void mediaDrop(QDropEvent* e,QEvent::Type phase){
  if(phase==QEvent::Drop){
   forgetMediaDrag();
   if(!media_sources::copyPossible(*e)){e->ignore();return;}
   const auto sources=media_sources::fromMime(e->mimeData(),true);
   const bool accepted=!sources.empty()&&(sources.local?openSources(sources.values):enqueueSources(sources.values));
   media_sources::copyReceipt(*e,accepted);return;
  }
  if(phase==QEvent::DragEnter||dragMime!=e->mimeData()){
   dragMime=e->mimeData();dragValid=!media_sources::fromMime(dragMime,true).empty();
  }
  media_sources::copyReceipt(*e,dragValid);
 }
 void dragEnterEvent(QDragEnterEvent* e)override{mediaDrop(e,QEvent::DragEnter);}
 void dragMoveEvent(QDragMoveEvent* e)override{mediaDrop(e,QEvent::DragMove);}
 void dragLeaveEvent(QDragLeaveEvent* e)override{forgetMediaDrag();e->accept();}
 void dropEvent(QDropEvent* e)override{mediaDrop(e,QEvent::Drop);}
 void initial(const QStringList& s){openSources(media_sources::arguments(s).values);}
#ifdef MYVID_QA
 void testKey(int k){QKeyEvent press(QEvent::KeyPress,k,Qt::NoModifier);eventFilter(video?static_cast<QWidget*>(video):videoHost,&press);}
 void performanceSelftest(const QString& file,qint64 processStartedNs){
  // The harness positively verifies its private, muted PipeWire sink.
  // An accidental direct invocation may not start a media stream here.
  if(processStartedNs<=0||qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||
    qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"||qEnvironmentVariable("PULSE_SINK")!="myvid_null"){
   fprintf(stderr,"Performance self-test requires isolated Weston and the private audio sink\n");QCoreApplication::exit(31);return;
  }
  changeVolume(5);
  bool rateOk=false;const auto requested=qEnvironmentVariable("MYVID_TEST_SPEED").toDouble(&rateOk);
  const double testSpeed=rateOk?qBound(0.3,requested,4.0):1.0;setSpeed(qRound(testSpeed*10));
  const qint64 opened=myvidPerfMonotonicNs();
  open(file);
  auto* check=new QTimer(this);
  check->setTimerType(Qt::PreciseTimer);
  connect(check,&QTimer::timeout,this,[this,check,opened,processStartedNs,testSpeed,eofObserved=qint64{0}]() mutable{
   const qint64 now=myvidPerfMonotonicNs();
   if(now-opened>45000000000LL){
    fprintf(stderr,"PERF timeout at position=%s; decoded=%s presented=%llu\n",
      qPrintable(get("time-pos")),qPrintable(get("decoded-video-frames")),
      static_cast<unsigned long long>(video?video->presentedFrames():0));
    check->stop();QCoreApplication::exit(32);return;
   }
   if(!video||!loadedSerial()||get("playback-eof")!="yes")return;
   if(eofObserved==0){eofObserved=now;return;}
   // Allow any already-queued last frame to reach paint; never seek or
   // change playback speed, and take a single settled measurement.
   if(now-eofObserved<300000000LL)return;
   const auto first=video->firstPresentedSteadyNs();
   if(first<opened||opened<processStartedNs||!video->presentedFrames()||get("volume").toInt()>5){
    fprintf(stderr,"PERF missing a first display paint or unsafe application volume\n");
    check->stop();QCoreApplication::exit(33);return;
   }
   bool validCounters=true;
   auto count=[this,&validCounters](const char* key){
    bool ok=false;const auto n=get(key).toLongLong(&ok);
    validCounters=validCounters&&ok&&n>=0;return QJsonValue(n);
   };
   QJsonObject sample{
    {"first_paint_ms",double(first-processStartedNs)/1000000.0},
    {"load_to_first_paint_ms",double(first-opened)/1000000.0},
    {"elapsed_ms",double(now-processStartedNs)/1000000.0},
    {"decoded",count("decoded-video-frames")},
    {"dropped",count("dropped-video-frames")},
    {"gpu_decoded",count("gpu-decoded-video-frames")},
    {"presented",qint64(video->presentedFrames())},{"actual_swaps",qint64(video->actualSwaps())},{"max_unique_swap_gap_ms",video->maximumUniqueSwapGapMs()},
    {"hardware_surface_paints",qint64(video->hardwareSurfacePaintedFrames())},
    {"audio",count("played-audio-frames")},
    {"backend",get("hwdec-current")},
    {"width",get("video-params/w").toInt()},
    {"height",get("video-out-params/h").toInt()},
    {"eof",true},
   };
   if(!validCounters||qAbs(get("speed").toDouble()-testSpeed)>0.001){
    fprintf(stderr,"PERF missing a native counter or playback was not at requested speed\n");
    check->stop();QCoreApplication::exit(34);return;
   }
   sample.insert("speed",testSpeed);sample.insert("rebuffer-events",get("rebuffer-events").toLongLong());sample.insert("rebuffer-wall-ms",get("rebuffer-wall-ms").toDouble());
   sample.insert("graphics",video->graphicsMetrics());
   // The requested environment value is not evidence of queue capacity.
   video_memory::CoreMemory core{};
   if(my_video_memory_stats(p,&core,sizeof(core))&&core.presentation_queue_known)
    sample.insert("video-present-queue-limit",qint64(core.presentation_queue_limit));
   sample.insert("present-preroll",get("present-preroll"));
   sample.insert("present-preroll-wait-ms",get("present-preroll-wait-ms").toDouble());
   for(const auto* key:{"late-video-frames","fifo-overwrite-video-frames","dequeued-video-frames","invalidated-video-frames",
         "video-send-total-us","video-send-max-us","video-receive-total-us","video-receive-max-us",
         "video-read-total-us","video-read-max-us","video-packets","seek-count","video-preroll-frames"}){
    const auto scalar=get(key);
    if(!scalar.isEmpty())sample.insert(QString::fromLatin1(key),scalar.toLongLong());
   }
   for(const auto* key:{"first-late-video-pts","last-late-video-pts","first-fifo-overwrite-video-pts","last-fifo-overwrite-video-pts"}){
    const auto scalar=get(key);
    if(!scalar.isEmpty())sample.insert(QString::fromLatin1(key),scalar.toDouble());
   }
   fprintf(stderr,"MYVID_PERF_JSON %s\n",QJsonDocument(sample).toJson(QJsonDocument::Compact).constData());
   check->stop();QCoreApplication::exit(0);
  });
  check->start(20);
 }
 void seekSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"||
     qEnvironmentVariable("PULSE_SINK")!="myvid_null"){
   fprintf(stderr,"Seek self-test requires the private display and audio sink\n");QCoreApplication::exit(41);return;
  }
  changeVolume(5);open(file);
  auto* check=new QTimer(this);check->setTimerType(Qt::PreciseTimer);
  connect(check,&QTimer::timeout,this,[this,check,started=myvidPerfMonotonicNs(),
      windowMinimize=qEnvironmentVariableIsSet("MYVID_SEEK_COMPOSITOR_MINIMIZE"),
      verifyStill=qEnvironmentVariableIsSet("MYVID_SEEK_VERIFY_PAUSED_STILL"),
      still=QImage{},stillContext=QPointer<QOpenGLContext>{},idleSeekCount=uint64_t{},
      entered=qint64{0},requested=qint64{0},expected=0.,frame=uint64_t{0},prior=uint64_t{0},
      stale=uint64_t{0},ticket=uint64_t{0},serial=quint64{0},phase=0,index=0]() mutable {
   const auto now=myvidPerfMonotonicNs();
   auto finish=[check](int code){check->stop();QCoreApplication::exit(code);};
   auto fail=[&](const char* why){
    fprintf(stderr,"SEEK failed: %s phase=%d index=%d target=%.3f pts=%.3f epoch=%llu prior=%llu\n",
      why,phase,index,expected,video?video->presentedPts():-1.,
      static_cast<unsigned long long>(video?video->presentedEpoch():0),static_cast<unsigned long long>(prior));
    finish(42);
   };
   auto emitSample=[](const QJsonObject& sample){
    fprintf(stderr,"MYVID_SEEK_JSON %s\n",QJsonDocument(sample).toJson(QJsonDocument::Compact).constData());
   };
   if(now-started>35000000000LL){fail("timeout");return;}
   if(serial&&loadedSerial()!=serial){fail("media changed");return;}
   if(phase==0){
    if(!video||!loadedSerial()||!video->presentedEpoch())return;
    if(get("volume").toDouble()>5){fail("unsafe test volume");return;}
    serial=loadedSerial();testKey(Qt::Key_Space);phase=1;entered=now;return;
   }
   if(phase==1){
    if(get("pause")!="yes"||now-entered<180000000LL)return;
    static constexpr double targets[]={5.80,1.13,11.63,7.25,4.91,9.40};
    prior=video->presentedEpoch();stale=video->staleSeekPaints();expected=targets[index];
    if(index==5){ // Three same-turn UI commands; only last may paint.
     cmd("seek","10.15","absolute+exact");
     cmd("seek","2.47","absolute+exact");
    }
    requested=myvidPerfMonotonicNs();
    ticket=cmd("seek",QString::number(expected,'f',3),"absolute+exact");if(!ticket){fail("seek admission refused");return;}
    phase=2;return;
   }
   if(phase==2){
    if(now-requested>5000000000LL){fail("no fresh frame after seek");return;}
    if(video->staleSeekPaints()!=stale){fail("stale seek swap");return;}
    const auto epoch=video->presentedEpoch();
    if(get("seek-ticket").toULongLong()!=ticket)return;
    if(get("seek-outcome")=="failed"){fail("native decoder rejected accepted seek");return;}
    if(get("seek-outcome")!="presented"||epoch==prior||video->seekingFrame())return;
    const auto pts=video->presentedPts(),target=expected;
    const auto presented=video->presentedSteadyNs();
    bool validDecodedPts=false,validTarget=false;
    const auto decodedPts=get("seek-frame-pts").toDouble(&validDecodedPts);
    const auto nativeTarget=get("seek-target").toDouble(&validTarget);
    if(get("seek-frame-epoch").toULongLong()!=epoch||!validTarget||
       qAbs(target-nativeTarget)>0.001||!validDecodedPts||qAbs(pts-decodedPts)>0.001||
       epoch<prior||!std::isfinite(pts)||qAbs(pts-target)>1.0/60+0.002||presented<requested){
     fail("wrong generation, PTS or timestamp");return;
    }
    emitSample({{"kind",index==5?"scrub":"paused"},{"target",target},{"pts",pts},
      {"previous_epoch",qint64(prior)},{"epoch",qint64(epoch)},{"ticket",qint64(ticket)},
      {"ms",double(presented-requested)/1000000.0},{"backend",get("hwdec-current")}});
    prior=epoch;frame=video->presentedFrames();entered=now;phase=3;return;
   }
   if(phase==3){
    if(get("pause")!="yes"||video->presentedEpoch()!=prior||
       video->presentedFrames()!=frame||video->staleSeekPaints()!=stale){fail("paused frame did not hold");return;}
    if(now-entered<150000000LL)return;
    if(++index<6){phase=1;return;}
    if(verifyStill&&!windowMinimize){
     still=video->grabFramebuffer();stillContext=video->context();idleSeekCount=get("seek-count").toULongLong();
     if(still.isNull()||!stillContext){fail("paused frame has no rendered pixels");return;}
     hide();entered=now;phase=7;return;
    }
    testKey(Qt::Key_Space);entered=now;phase=4;return;
   }
   if(phase==7){
    if(isVisible()||get("pause")!="yes"){fail("paused video failed to stay withdrawn");return;}
    if(now-entered<350000000LL)return;
    show();entered=now;phase=8;return;
   }
   if(phase==8){
    if(now-entered>2200000000LL){fail("paused window did not remap");return;}
    if(!windowHandle()||!windowHandle()->isExposed()||now-entered<150000000LL)return;
    const auto restored=video->grabFramebuffer();
    if(restored.size()!=still.size()||!stillContext||video->context()!=stillContext||
       get("pause")!="yes"||video->presentedEpoch()!=prior||video->presentedFrames()!=frame||
       get("seek-count").toULongLong()!=idleSeekCount){fail("paused surface restore changed the media frame or GL context");return;}
    int colored=0,changed=0;
    for(int y=1;y<=9;y++)for(int x=1;x<=9;x++){
     const int px=still.width()*x/10,py=still.height()*y/10;
     const auto a=still.pixelColor(px,py),b=restored.pixelColor(px,py);
     if(qMax(a.red(),qMax(a.green(),a.blue()))>30)++colored;
     if(qMax(qAbs(a.red()-b.red()),qMax(qAbs(a.green()-b.green()),qAbs(a.blue()-b.blue())))>2)++changed;
    }
    if(colored<20||changed>1){fail("paused surface restore lost its previous rendered pixels");return;}
    emitSample({{"kind","paused-still"},{"colored",colored},{"changed",changed},{"context-preserved",true}});
    testKey(Qt::Key_Space);entered=now;phase=4;return;
   }
   if(phase==4){
    if(now-entered>3000000000LL){fail("playback stuck after seek");return;}
    if(get("pause")!="no"||video->presentedFrames()<frame+5||video->presentedPts()<=expected+0.07)return;
    if(windowMinimize)showMinimized();else hide();
    entered=now;phase=5;return;
   }
   if(phase==5){
    const bool withdrawn=windowMinimize?isMinimized():!isVisible();
    if(now-entered>1000000000LL){fail("window did not withdraw");return;}
    if(!withdrawn||now-entered<350000000LL)return;
    if(windowMinimize)showNormal();else show();
    frame=video->presentedFrames();expected=video->presentedPts();entered=now;phase=6;return;
   }
   if(now-entered>2200000000LL){fail("playback stuck after restore");return;}
   if(isMinimized()||video->presentedFrames()<frame+5||video->presentedPts()<=expected+0.07)return;
   emitSample({{"kind","complete"},{"lifecycle",windowMinimize?"minimize":"hide-show"}});finish(0);
  });
  check->start(8);
 }
 void memoryCleanupSelftest(const QString& file){
  if(QA_ENV_SET("MYVID_HEADLESS_TEST")){
   fprintf(stderr,"Memory cleanup test requires a private visible compositor\n");QCoreApplication::exit(61);return;
  }
  changeVolume(5);open(file);
  auto timer=new QTimer(this);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();
  connect(timer,&QTimer::timeout,this,[this,timer,elapsed,phase=0,entered=qint64(0),texture=GLuint(0),reclaims=0u]()mutable{
   const qint64 now=elapsed->elapsed();
   auto fail=[&](const char* reason){fprintf(stderr,"MEMORY_SELFTEST %s phase=%d\n",reason,phase);timer->stop();QCoreApplication::exit(62);};
   if(now>15000){fail("timeout");return;}
   if(!video)return;
   switch(phase){
    case 0:
     if(video->presentedFrames()<2||!video->videoPlaneName())return;
     texture=video->videoPlaneName();reclaims=video->confirmedIdleReclaims();
     cmd("set","pause","yes");phase=1;return;
    case 1:
     if(get("pause")!="yes"||get("ui-dormant")!="yes"||this->timer.isActive())return;
     phase=2;entered=now;return;
    case 2:
     if(now-entered<550)return;
     if(get("ui-dormant")!="yes"||this->timer.isActive()){fail("idle timer remained active");return;}
     if(texture!=video->videoPlaneName()||reclaims!=video->confirmedIdleReclaims()){fail("pause retired target");return;}
     cmd("set","pause","no");phase=3;return;
    case 3:
     if(get("playback-eof")!="yes"||get("ui-dormant")!="yes"||this->timer.isActive())return;
     phase=4;entered=now;return;
    case 4:
     if(now-entered<550)return;
     if(get("ui-dormant")!="yes"||this->timer.isActive()){fail("idle timer remained active");return;}
     if(texture!=video->videoPlaneName()||reclaims!=video->confirmedIdleReclaims()){fail("EOF retired target");return;}
     cmd("stop");phase=5;return;
    case 5:
     if(get("idle-active")!="yes"||video->videoPlaneName()||video->confirmedIdleReclaims()==reclaims)return;
     fprintf(stderr,"MEMORY_SELFTEST retained_pause=1 retained_eof=1 reclaimed_stop=1\n");
     timer->stop();QCoreApplication::exit(0);return;
   }
  });
  timer->start(20);
 }
 void idleWakeSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||
     qEnvironmentVariable("PULSE_SINK")!="myvid_null"||!idleUiEvents){
   QCoreApplication::exit(74);return;
  }
  auto* check=new QTimer(this);
  connect(check,&QTimer::timeout,this,[this,check,file,step=0,
      start=myvidPerfMonotonicNs(),seekTicket=uint64_t{},opened=quint64{}]() mutable {
   auto finish=[check](int code){check->stop();QCoreApplication::exit(code);};
   if(myvidPerfMonotonicNs()-start>9'000'000'000LL){
    fprintf(stderr,"IDLE-WAKE timeout step=%d timer=%d idle=%s path=%s\n",
      step,timer.isActive(),qPrintable(get("ui-dormant")),qPrintable(get("path")));
    finish(75);return;
   }
   if(step==0&&get("ui-dormant")=="yes"&&!timer.isActive()){
    changeVolume(3);step++;return;
   }
   if(step==1&&get("volume").toDouble()==3&&!timer.isActive()){
    open(file);step++;return;
   }
   if(step==2&&get("path")==file&&timer.isActive()&&loadedSerial()&&
       get("decoded-video-frames").toULongLong()>1){
    opened=loadedSerial();togglePause();step++;return;
   }
   if(step==3&&get("pause")=="yes"&&get("ui-dormant")=="yes"&&!timer.isActive()){
    seekTicket=cmd("seek","0.75","absolute+exact");if(!seekTicket){finish(76);return;}
    step++;return;
   }
   if(step==4&&get("seek-ticket").toULongLong()==seekTicket&&get("seek-outcome")=="presented"&&get("ui-dormant")=="yes"&&!timer.isActive()&&!seekView().requestedTicket){
    cmd("stop");step++;return;
   }
   if(step==5&&get("ui-dormant")=="yes"&&!timer.isActive()&&
       get("path").isEmpty()&&tracksSnapshot.isEmpty()){
    open(file);step++;return;
   }
   if(step==6&&get("path")==file&&timer.isActive()&&loadedSerial()>opened){
    fprintf(stderr,"IDLE-WAKE PASS volume, open, exact seek, stop, reopen\n");
    finish(0);
   }
  });
  check->start(8);
 }
 void tooltipSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"){QCoreApplication::exit(81);return;}
  changeVolume(5);open(file);auto check=new QTimer(this);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();
  connect(check,&QTimer::timeout,this,[this,check,elapsed]{
   if(elapsed->elapsed()>8000){check->stop();QCoreApplication::exit(82);return;}
   if(!video||video->presentedFrames()<2)return;
   reveal();positionBar();const auto local=play->rect().center();QHelpEvent help(QEvent::ToolTip,local,play->mapToGlobal(local));QApplication::sendEvent(play,&help);
   const auto tip=hints->visibleRect();bool ok=!tip.isEmpty()&&videoHost->rect().contains(tip)&&tip==video->tooltipBlurGeometry();
   const auto at=seek->rect().center();QMouseEvent move(QEvent::MouseMove,QPointF(at),seek->mapToGlobal(at),Qt::NoButton,Qt::NoButton,Qt::NoModifier);QApplication::sendEvent(seek,&move);
   ok=ok&&!hints->visibleRect().isEmpty()&&hints->visibleRect()==video->tooltipBlurGeometry();
   auto tipLabel=videoHost->findChild<QLabel*>("myvidHint");ok=ok&&tipLabel&&tipLabel->text().split('\n').size()<=2&&tipLabel->text().contains(QRegularExpression("^[0-9]+:[0-9]{2}\\.[0-9]{3}"));
   hints->showTip(seek,seek->mapToGlobal(at),QString(300,'X')+"\nSecond\nThird\nFourth\nFifth");
   ok=ok&&tipLabel&&tipLabel->text().split('\n').size()==3&&tipLabel->width()<=340&&!tipLabel->text().contains("Fourth");
   QEvent leave(QEvent::Leave);QApplication::sendEvent(seek,&leave);ok=ok&&hints->visibleRect().isEmpty()&&video->tooltipBlurGeometry().isEmpty();
   for(auto *w:QApplication::topLevelWidgets())if(w->isVisible()&&QByteArray(w->metaObject()->className())=="QTipLabel")ok=false;
   fprintf(stderr,"TOOLTIP_SELFTEST %s\n",ok?"PASS":"FAIL");check->stop();QCoreApplication::exit(ok?0:83);
  });check->start(30);
 }
 void subtitlePanelSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"||qEnvironmentVariable("PULSE_SINK")!="myvid_null"){QCoreApplication::exit(84);return;}
  changeVolume(5);open(file);auto check=new QTimer(this);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();
  connect(check,&QTimer::timeout,this,[this,check,elapsed,file,step=0,source=quint64{},panel=QPointer<QWidget>{},selected=QString{},trackCount=0,nativePhase=0,nativeBefore=0]()mutable{
   auto finish=[&](bool ok,const char* why){fprintf(stderr,"SUBTITLE_PANEL %s step=%d %s\n",ok?"PASS":"FAIL",step,why);check->stop();QCoreApplication::exit(ok?0:97);};
   const bool native=qEnvironmentVariable("MYVID_TEST_NATIVE_PANEL_WHEEL")=="1";
   if(elapsed->elapsed()>(native?35000:17000)){finish(false,"timeout");return;}
   auto dbl=[&](QWidget* target,QPoint at){
    for(auto type:{QEvent::MouseButtonPress,QEvent::MouseButtonRelease,QEvent::MouseButtonDblClick,QEvent::MouseButtonRelease}){
     QMouseEvent press(type,QPointF(at),target->mapToGlobal(at),Qt::LeftButton,type==QEvent::MouseButtonRelease?Qt::NoButton:Qt::LeftButton,Qt::NoModifier);
     QApplication::sendEvent(target,&press);
    }
   };
   if(step==0){
    if(!loadedSerial()||!video||video->actualSwaps()<2)return;
    struct PaintProbe final:QObject{
     QElapsedTimer clock;
     explicit PaintProbe(QWidget* widget):QObject(widget){clock.start();widget->installEventFilter(this);}
     bool eventFilter(QObject* object,QEvent* event)override{
      if(event->type()==QEvent::Paint){
       object->removeEventFilter(this);
       auto* widget=static_cast<QWidget*>(object);
       const auto* hash=widget->findChild<QLineEdit*>("subtitleMovieHash");
       widget->setProperty("paintedBeforeHash",hash&&hash->text().isEmpty());
       fprintf(stderr,"SUBTITLE_FIRST_PAINT us=%lld hash_pending=%d\n",static_cast<long long>(clock.nsecsElapsed()/1000),hash&&hash->text().isEmpty());
      }
      return false;
     }
    };
    source=loadedSerial();QElapsedTimer input;input.start();subtitles();panel=subtitleSearchPanel;if(!panel){finish(false,"missing search panel");return;}
    auto probe=new PaintProbe(panel);probe->clock=input;
    panel->setProperty("myvidSearchFixture",true);step=1;return;
   }
   if(step<=6&&(!panel||panel!=subtitleSearchPanel||source!=loadedSerial())){finish(false,"search panel/source identity");return;}
   if(step<=6){
    auto query=panel->findChild<QLineEdit*>("subtitleQuery"),hash=panel->findChild<QLineEdit*>("subtitleMovieHash");
    auto include=panel->findChild<QCheckBox*>("subtitleIncludeHash");auto search=panel->findChild<QPushButton*>("subtitleSearchButton");
    auto results=panel->findChild<QListWidget*>("subtitleResults");
    auto next=panel->findChild<QPushButton*>("subtitleNextPage");
    if(!query||!hash||!include||!search||!results||!next){finish(false,"missing search widgets");return;}
    if(step==1){
     if(hash->text().isEmpty())return;
     auto download=panel->findChild<QPushButton*>("subtitleDownloadButton");
     fprintf(stderr,"PRE_SEARCH panel=%dx%d\n",panel->width(),panel->height());
     if(!download||!results->isHidden()||!download->isHidden()||!next->isHidden()||panel->width()<results->sizeHint().width()){finish(false,"empty results shown");return;}
     if(query->text()!=qEnvironmentVariable("MYVID_TEST_SUBTITLE_TITLE")||!hash->isReadOnly()||!include->isEnabled()||include->isChecked()||
        results->count()!=0||panel->property("fixtureRequests").toInt()!=0){finish(false,"incorrect defaults or auto-search");return;}
     if(!panel->property("paintedBeforeHash").toBool()){finish(false,"panel waited for hash");return;}
     query->setText("Obsolete title");search->click();
     if(!query->isEnabled()||!include->isEnabled()){finish(false,"editing blocked by search");return;}
     query->setText("Discarded edit");search->click();
     query->setText("Typed fixture title");search->click();
     if(panel->property("fixtureRequests").toInt()!=1){finish(false,"parallel duplicate searches");return;}
     step=2;return;
    }
    if(step==2){
     if(results->count()!=50)return;
     if(!next->isVisible()||!next->isEnabled()||!results->isVisible()||!videoHost->rect().contains(panel->geometry())||results->visibleRegion().isEmpty()){finish(false,"expanded results clipped");return;}
     if(panel->property("fixtureRequests").toInt()!=2||panel->property("fixtureQuery").toString()!="Typed fixture title"||!panel->property("fixtureHash").toString().isEmpty()){finish(false,"title-only search");return;}
     closeInline();subtitles();
     if(subtitleSearchPanel!=panel||query->text()!="Typed fixture title"||results->count()!=50||panel->property("fixtureRequests").toInt()!=2){finish(false,"reopen lost state or repeated request");return;}
     include->setChecked(true);
     if(!results->isHidden()||results->count()){finish(false,"stale results after filter change");return;}
     search->click();step=3;return;
    }
    if(step==3){
     if(results->count()!=50)return;
     if(!next->isHidden()||!results->isVisible()){finish(false,"single page navigation");return;}
     if(panel->property("fixtureRequests").toInt()!=3||panel->property("fixtureHash").toString()!=hash->text()){finish(false,"explicit hash search");return;}
     auto* scrollbar=results->verticalScrollBar();if(!scrollbar||scrollbar->maximum()<=scrollbar->minimum()){finish(false,"no actual scroll range");return;}
     if(scrollbar->width()!=6){finish(false,"scrollbar width");return;}
     if(native){
      const int wire=qEnvironmentVariableIntValue("MYVID_TEST_PANEL_WIRE");
      auto ready=[this](QWidget* widget,const char* phase){
       const auto point=widget->mapTo(this,widget->rect().center());
       fprintf(stderr,"PANEL_NATIVE_READY %s %d %d\n",phase,point.x(),point.y());
      };
      if(nativePhase==0){
       nativeBefore=volume->value();nativeScrollWire=0;nativeScrollProbe=results->viewport();nativeScrollProbe->installEventFilter(this);
       scrollbar->setValue(scrollbar->maximum());ready(results->viewport(),"bottom");nativePhase=1;return;
      }
      if(nativePhase==1){
       if(nativeScrollWire!=-wire)return;
       if(volume->value()!=nativeBefore||scrollbar->value()!=scrollbar->maximum()){finish(false,"native bottom wheel escaped");return;}
       nativeScrollWire=0;scrollbar->setValue(scrollbar->minimum());ready(results->viewport(),"top");nativePhase=2;return;
      }
      if(nativePhase==2){
       if(nativeScrollWire!=wire)return;
       if(volume->value()!=nativeBefore||scrollbar->value()!=scrollbar->minimum()){finish(false,"native top wheel escaped");return;}
       nativeScrollProbe->removeEventFilter(this);nativeScrollProbe=nullptr;closeInline();
       changeVolume(0);testWheelAngle=0;wheelTesting=true;ready(video,"outside");nativePhase=3;return;
      }
      if(nativePhase==3){
       if(testWheelAngle!=wire)return;
       if(volume->value()!=100){finish(false,"outside physical wheel lost detents");return;}
       wheelTesting=false;changeVolume(5);subtitles();nativePhase=4;
      }
     }else{
      auto wheel=[&](int delta){auto at=results->viewport()->rect().center();QWheelEvent event(at,results->viewport()->mapToGlobal(at),QPoint(),QPoint(0,delta),Qt::NoButton,Qt::NoModifier,Qt::NoScrollPhase,false);QApplication::sendEvent(results->viewport(),&event);};
      const int before=volume->value();
      scrollbar->setValue(scrollbar->minimum());wheel(-120);
      if(scrollbar->value()==scrollbar->minimum()||volume->value()!=before){finish(false,"normal list scroll");return;}
      scrollbar->setValue(scrollbar->maximum());wheel(-120);wheel(-120);
      scrollbar->setValue(scrollbar->minimum());wheel(120);wheel(120);
      if(volume->value()!=before){finish(false,"wheel escaped panel");return;}
     }
     results->setCurrentRow(0);results->scrollToTop();dbl(results->viewport(),results->visualItemRect(results->item(0)).center());step=4;return;
    }
    if(step==4){
     const auto sid=get("sid");if(sid.isEmpty()||sid=="no"||sid.toLongLong()<1000000)return;
     selected=sid;trackCount=tracksSnapshot.size();
     // Reopen and attach the same cached result by double-click. No duplicate track or provider request.
     closeInline();subtitles();if(subtitleSearchPanel!=panel||!include->isChecked()||results->count()!=50){finish(false,"hash/result retention");return;}
     dbl(results->viewport(),results->visualItemRect(results->item(0)).center());step=5;return;
    }
    if(step==5){
     auto download=panel->findChild<QPushButton*>("subtitleDownloadButton");if(!download||!download->isEnabled())return;
     if(get("sid")!=selected||tracksSnapshot.size()!=trackCount||panel->property("fixtureRequests").toInt()!=3){finish(false,"duplicate attachment/search");return;}
     closeInline();step=6;return;
    }
    if(step==6){
     const bool wasPaused=get("pause")=="yes";const bool wasFull=isFullScreen();
     dbl(video,video->rect().center());
     if(isFullScreen()!=wasFull||controlModel.project(UiControlsModel::Pause,wasPaused,seekNow())==wasPaused){finish(false,"video doubleclick");return;}
     // Background of the transport, not an actual button/slider hit.
     reveal();positionBar();QPoint empty(-1,-1);
     for(int y=0;y<bar->height()&&empty.x()<0;++y)for(int x=0;x<bar->width();++x){
      bool active=false;for(auto* child=bar->childAt(QPoint(x,y));child&&child!=bar;child=child->parentWidget())
       if(qobject_cast<QAbstractButton*>(child)||qobject_cast<QAbstractSlider*>(child)||qobject_cast<QLineEdit*>(child)){active=true;break;}
      if(!active){empty=QPoint(x,y);break;}
     }
     if(empty.x()<0){finish(false,"no transport background");return;}
     const auto pause=controlModel.project(UiControlsModel::Pause,wasPaused,seekNow());
     dbl(bar,empty);
     if(isFullScreen()==wasFull||controlModel.project(UiControlsModel::Pause,wasPaused,seekNow())!=pause){finish(false,"transport doubleclick");return;}
     open(file);step=7;return;
    }
   }
   if(step==7&&loadedSerial()!=source&&loadedSerial()){
    if(get("path").isEmpty()){
     subtitles();
     if(subtitleSearchPanel)finish(false,"unbound search during source change");
     return;
    }
    subtitles();auto replacement=subtitleSearchPanel;
    if(!replacement||replacement==panel||replacement->property("fixtureRequests").toInt()!=0||replacement->findChild<QLineEdit*>("subtitleQuery")->text()!=qEnvironmentVariable("MYVID_TEST_SUBTITLE_TITLE")){finish(false,"new-source search reset");return;}
    finish(true,"explicit search, hash, retained results, duplicate attach, scroll boundaries, doubleclick, new source");
   }
  });check->start(25);
 }
 void controlsSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"){QCoreApplication::exit(84);return;}
  changeVolume(5);open(file);
  if(qEnvironmentVariableIsSet("MYVID_CONTROL_TEST_FULLSCREEN"))fullscreen();
  auto check=new QTimer(this);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();
  connect(check,&QTimer::timeout,this,[this,check,elapsed,step=0,started=qint64{0}]()mutable{
   auto finish=[&](bool ok){
    fprintf(stderr,"CONTROLS_SELFTEST %s step=%d hovered=%d timer=%d visible=%d\n",ok?"PASS":"FAIL",step,controlModel.hovered(),hideTimer.remainingTime(),bar->isVisible());
    check->stop();QCoreApplication::exit(ok?0:85);
   };
   auto move=[&](QWidget* target,QPoint point){
    QMouseEvent event(QEvent::MouseMove,QPointF(point),target->mapToGlobal(point),Qt::NoButton,Qt::NoButton,Qt::NoModifier);
    QApplication::sendEvent(target,&event);
   };
   auto top=[&](int x){return QPoint(x,video->height()/4);};
   auto bottom=[&]{return QPoint(video->width()/2,video->height()*2/3);};
   if(elapsed->elapsed()>14000){finish(false);return;}
   if(step==0){
    if(!canHideControls()||!video||video->presentedFrames()<2)return;
    const std::unique_ptr<QMenu> options(optionsMenu()),subtitles(subtitleMenu());
    const QSet<QString> duplicates={"Open files...","Open URLs...","Queue","Play","Pause","Mute / unmute",
         "Subtitles","Video adjustments...","Fullscreen","Exit fullscreen"};
    bool reset=false,globe=false,plus=false;
    for(auto a:options->actions()){
     if(duplicates.contains(a->text())||a->text().startsWith("MyVid ")||a->text()==tr("Theme")){finish(false);return;}
     if(auto submenu=a->menu())for(auto child:submenu->actions())if(duplicates.contains(child->text())){finish(false);return;}
    }
    for(auto a:subtitles->actions()) {reset|=a->text()=="Reset subtitle delay";globe|=a->text().startsWith("Download")&&a->property("myvidSymbol").toInt()==1;plus|=a->text().startsWith("Add subtitle")&&a->property("myvidSymbol").toInt()==2;}
    // The palette-derived symbol is drawn by MenuRow rather than a
    // frozen QIcon. Check that both actual glyph rasters remain distinct
    // from the no-symbol row and from each other.
    auto glyph=[](int n){MenuRow row(QIcon(),QString(),false,false,n);row.resize(112,32);row.setAttribute(Qt::WA_UnderMouse,false);return row.grab().toImage().copy(9,0,18,32);};
    const auto blank=glyph(0),earth=glyph(1),add=glyph(2);
    if(reset||!globe||!plus||blank==earth||blank==add||earth==add){finish(false);return;}
    move(video,top(40));hideTimer.start(40);step=1;started=elapsed->elapsed();return;
   }
   if(step==1){
    if(!bar->isHidden()){if(elapsed->elapsed()-started>1000)finish(false);return;}
    // Moving in the top half, even across multiple positions, does nothing.
    move(video,top(80));move(video,top(100));
    QEnterEvent enter(QPointF(top(100)),QPointF(top(100)),video->mapToGlobal(top(100)));
    QApplication::sendEvent(video,&enter);
    if(!bar->isHidden()||hideTimer.isActive()){finish(false);return;}
    // Secondary activation in either half opens only the menu, not
    // transport. Clicking does not manufacture mouse movement.
    for(const auto at:{top(110),QPoint(video->width()/3,video->height()*2/3)}){
     for(auto type:{QEvent::MouseButtonPress,QEvent::MouseButtonRelease}){
      QMouseEvent right(type,QPointF(at),video->mapToGlobal(at),Qt::RightButton,type==QEvent::MouseButtonPress?Qt::RightButton:Qt::NoButton,Qt::NoModifier);QApplication::sendEvent(video,&right);
     }
     if(!inlinePopup||!bar->isHidden()||hideTimer.isActive()){finish(false);return;}
     auto trackRows=inlinePopup->findChildren<QPushButton*>();for(auto row:trackRows)if(row->text()==tr("Audio track")){row->click();break;}
     if(popupStack.size()!=2||!bar->isHidden()){finish(false);return;}closeInline();
     if(!bar->isHidden()||hideTimer.isActive()){finish(false);return;}
    }
    move(video,bottom());
    if(bar->isHidden()||!hideTimer.isActive()||hideTimer.interval()!=UiControlsModel::hideMs()){finish(false);return;}
    // Enter a real child of the visible control bar and remain entirely still.
    move(play,play->rect().center());
    if(!controlModel.hovered()||hideTimer.isActive()){finish(false);return;}
    step=2;started=elapsed->elapsed();return;
   }
   if(step==2){
    if(bar->isHidden()||hideTimer.isActive()||!controlModel.hovered()){finish(false);return;}
    if(elapsed->elapsed()-started<UiControlsModel::hideMs()+200)return;
    // Leaving into the top half starts a fresh full timeout, then top-half
    // motion must not keep it alive. A pending released seek is not a hold.
    move(video,top(120));
    const auto actual=seekView();my_ui_seek_requested(seekModel,123456,0,seekNow());
    const bool releasedSeekHolds=controlsHeld();my_ui_seek_requested(seekModel,actual.requestedTicket,actual.requestedPosition,seekNow());
    if(releasedSeekHolds||controlModel.hovered()||!hideTimer.isActive()||hideTimer.remainingTime()<UiControlsModel::hideMs()-150){finish(false);return;}
    step=3;started=elapsed->elapsed();return;
   }
   if(step==3){
    const auto age=elapsed->elapsed()-started;
    if(age<UiControlsModel::hideMs()-250){
     move(video,top(120+int(age%100)));
     if(bar->isHidden()||!hideTimer.isActive()){finish(false);return;}
     return;
    }
    if(!bar->isHidden()){if(age>UiControlsModel::hideMs()+500)finish(false);return;}
    move(video,top(240));if(!bar->isHidden()){finish(false);return;}
    cmd("set","pause","yes");step=4;return;
   }
   if(step==4){
    if(get("pause")!="yes")return;
    if(!bar->isHidden()||hideTimer.isActive()){finish(false);return;}
    move(video,bottom());
    if(bar->isHidden()||!hideTimer.isActive()){finish(false);return;}
    hideTimer.start(40);step=8;started=elapsed->elapsed();return;
   }
   if(step==8){
    if(!bar->isHidden()){if(elapsed->elapsed()-started>1000)finish(false);return;}
    cmd("set","pause","no");step=5;return;
   }
   if(step==5){
    if(get("pause")!="no"||!canHideControls())return;
    if(!bar->isHidden()||hideTimer.isActive()){finish(false);return;}
    contextMenu(videoHost->mapToGlobal(videoHost->rect().center()));
    if(!inlinePopup||hideTimer.isActive()){finish(false);return;}
    step=6;started=elapsed->elapsed();return;
   }
   if(step==6){
    if(elapsed->elapsed()-started<150)return;
    if(!inlinePopup||!bar->isHidden()||hideTimer.isActive()){finish(false);return;}
    closeInline();step=7;started=elapsed->elapsed();return;
   }
   if(!bar->isHidden()||hideTimer.isActive()){finish(false);return;}
   // The pointer has not moved since the paused interaction. A same-point
   // synthetic event must not re-open the overlay after a popup closes.
   move(video,bottom());if(!bar->isHidden()||hideTimer.isActive()){finish(false);return;}
   move(video,bottom()+QPoint(20,0));finish(!bar->isHidden()&&hideTimer.isActive());
  });check->start(25);
 }
 void wheelSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"){QCoreApplication::exit(86);return;}
  changeVolume(0);wheelTesting=true;
  // The private headless seat reports its implicit primary as TouchPad.
  // Model physical detents and smooth gestures with explicit test devices.
  auto* mouse=new QPointingDevice(QStringLiteral("wheel selftest mouse"),4321,QInputDevice::DeviceType::Mouse,QPointingDevice::PointerType::Generic,QInputDevice::Capability::Position,1,3,QString(),QPointingDeviceUniqueId(),this);
  auto* touchpad=new QPointingDevice(QStringLiteral("wheel selftest touchpad"),4322,QInputDevice::DeviceType::TouchPad,QPointingDevice::PointerType::Finger,QInputDevice::Capability::Position,2,0,QString(),QPointingDeviceUniqueId(),this);
  const bool native=qEnvironmentVariableIsSet("MYVID_WHEEL_TEST_NATIVE");
  const bool midpoint=qEnvironmentVariableIntValue("MYVID_WHEEL_TEST_MIDPOINT")==1;
  const auto expected=qEnvironmentVariableIntValue("MYVID_WHEEL_EXPECT_FACTOR");
  const bool early=qEnvironmentVariableIntValue("MYVID_WHEEL_TEST_EARLY")==1;
  const bool cancel=qEnvironmentVariableIntValue("MYVID_WHEEL_TEST_EARLY_CANCEL")==1;
  const bool gesture=qEnvironmentVariableIntValue("MYVID_WHEEL_TEST_EARLY_GESTURE")==1;
  if(early){
   QWheelEvent probe(QPointF(10,10),QPointF(10,10),QPoint(),QPoint(0,120),Qt::NoButton,Qt::NoModifier,Qt::NoScrollPhase,false,Qt::MouseEventNotSynthesized,mouse);
   if(physicalWheel.multiplier(&probe)!=0||expected!=2500000){fprintf(stderr,"WHEEL_EARLY prerequisite failed factor=%d expected=%d\n",physicalWheel.multiplier(&probe),expected);QTimer::singleShot(0,this,[]{QCoreApplication::exit(89);});return;}
   for(int i=0;i<20;++i){
    QWheelEvent e(QPointF(10,10),QPointF(10,10),QPoint(),QPoint(0,300),Qt::NoButton,Qt::NoModifier,Qt::NoScrollPhase,false,Qt::MouseEventNotSynthesized,mouse);
    QApplication::sendEvent(bar,&e);
   }
   // A horizontal-only smooth packet cannot cancel the 20 pending detents
   // or fall back to a simultaneous pixel-Y estimate.
   QWheelEvent horizontal(QPointF(10,10),QPointF(10,10),QPoint(0,99),QPoint(300,0),Qt::NoButton,Qt::NoModifier,Qt::ScrollUpdate,false,Qt::MouseEventNotSynthesized,touchpad);
   QApplication::sendEvent(bar,&horizontal);
   if(cancel)changeVolume(17);
   else if(gesture){
    QWheelEvent smooth(QPointF(10,10),QPointF(10,10),QPoint(0,1),QPoint(),Qt::NoButton,Qt::NoModifier,Qt::ScrollUpdate,false,Qt::MouseEventNotSynthesized,touchpad);
    QApplication::sendEvent(bar,&smooth); // nonzero vertical but <1%, supersedes pending physical stream
   }
  }else open(file);
  auto check=new QTimer(this);auto clock=std::make_shared<QElapsedTimer>();clock->start();
  connect(check,&QTimer::timeout,this,[this,check,clock,native,midpoint,expected,file,cancel,gesture,mouse,touchpad,step=early?-1:0,phaseAt=qint64{},upMid=false,downMid=false]() mutable{
   auto finish=[&](bool ok){fprintf(stderr,"WHEEL_SELFTEST %s step=%d volume=%d angle=%lld\n",ok?"PASS":"FAIL",step,volume->value(),static_cast<long long>(testWheelAngle));check->stop();QCoreApplication::exit(ok?0:88);};
   auto event=[&](int angle,int pixel,Qt::ScrollPhase phase=Qt::NoScrollPhase){return QWheelEvent(QPointF(10,10),QPointF(10,10),QPoint(0,pixel),QPoint(0,angle),Qt::NoButton,Qt::NoModifier,phase,false,Qt::MouseEventNotSynthesized,phase==Qt::NoScrollPhase?mouse:touchpad);};
   auto send=[&](QWidget* target,int angle,int pixel,Qt::ScrollPhase phase=Qt::NoScrollPhase){auto e=event(angle,pixel,phase);e.ignore();QApplication::sendEvent(target,&e);};
   if(clock->elapsed()>20000){finish(false);return;}
   if(step==-1){
    auto probe=event(120,0);if(physicalWheel.multiplier(&probe)!=expected){if(clock->elapsed()>4000)finish(false);return;}
    if(volume->value()!=(cancel?17:gesture?0:100)||testWheelAngle!=6000){finish(false);return;}
    fprintf(stderr,"WHEEL_EARLY %s volume=%d angle=6000\n",cancel?"CANCEL":gesture?"GESTURE_CANCEL":"REPLAY",volume->value());
    changeVolume(0);open(file);step=0;return;
   }
   if(step==0){
    if(!loadedSerial()||!video||video->presentedFrames()<2)return;
    auto probe=event(120,0);if(physicalWheel.multiplier(&probe)!=expected){if(clock->elapsed()>4000)finish(false);return;}
    changeVolume(0);testWheelAngle=0;
    if(native){fprintf(stderr,"WHEEL_READY up20\n");step=1;return;}
    const int a=qRound(120.0*expected/1000000.);
    // Multiple receivers, a real ignored event routed through Qt, and
    // exactly 20 detents must yield 100, without duplicate parent dispatch.
    for(int i=0;i<20;++i)send(i%3==0?bar:i%3==1?static_cast<QWidget*>(volume):static_cast<QWidget*>(video),a,15);
    if(volume->value()!=100||testWheelAngle!=20*a){finish(false);return;}
    for(int i=0;i<20;++i)send(video,-a,-15);
    if(volume->value()!=0||testWheelAngle!=0){finish(false);return;}
    // The source discriminator must be real Qt phase/device routing, not
    // an assumption that all angle-bearing events are physical detents.
    changeVolume(50);
    send(video,0,-1,Qt::ScrollUpdate);send(volume,a,0);
    if(volume->value()!=55){finish(false);return;}
    send(video,0,1,Qt::ScrollUpdate);send(video,-a,0);
    if(volume->value()!=50){finish(false);return;}
    if(a>=10){
     send(video,-a/10,0);changeVolume(51);send(video,a,0);
     if(volume->value()!=56){finish(false);return;}
    }
    changeVolume(50);
    // A gesture may mix angle and pixel packets. A horizontal angle vector
    // must neither use pixel-Y fallback nor consume the vertical remainder.
    send(video,12,0,Qt::ScrollUpdate);
    QWheelEvent horizontal(QPointF(10,10),QPointF(10,10),QPoint(0,99),QPoint(120,0),Qt::NoButton,Qt::NoModifier,Qt::NoScrollPhase,false,Qt::MouseEventNotSynthesized,mouse);
    horizontal.ignore();QApplication::sendEvent(video,&horizontal);
    send(video,0,10,Qt::ScrollUpdate);
    if(volume->value()!=51){finish(false);return;}
    send(video,0,-19,Qt::ScrollUpdate);send(video,0,0,Qt::ScrollEnd);send(video,0,20,Qt::ScrollUpdate);
    if(volume->value()!=52){finish(false);return;}
    send(video,0,-19,Qt::ScrollUpdate);send(video,0,20,Qt::ScrollBegin);
    if(volume->value()!=53){finish(false);return;}
    fprintf(stderr,"WHEEL_STREAM_BOUNDARIES PASS physical, mixed, manual, horizontal, begin/end\n");
    // A nested menu can occupy the bar's region in a constrained layout.
    // Qt's fallback receiver may be the volume slider; its global hit must
    // be fenced exactly like video, host and bar receivers.
    contextMenu(controlAnchor(moreButton));
    auto* cascade=inlinePopup?inlinePopup->findChild<QPushButton*>():nullptr;
    if(inlinePopup){for(auto* row:inlinePopup->findChildren<QPushButton*>())if(row->property("myvidSubmenu").toBool()&&row->isEnabled()){cascade=row;break;}}
    if(!cascade||!cascade->property("myvidSubmenu").toBool()){finish(false);return;}
    cascade->click();
    if(popupStack.size()!=2||!inlinePopup||!inlinePopup->property("myvidCascade").toBool()){finish(false);return;}
    const auto local=volume->rect().center(),global=volume->mapToGlobal(local),hostPoint=videoHost->mapFromGlobal(global);
    inlinePopup->move(qBound(0,hostPoint.x()-inlinePopup->width()/2,qMax(0,videoHost->width()-inlinePopup->width())),qBound(0,hostPoint.y()-inlinePopup->height()/2,qMax(0,videoHost->height()-inlinePopup->height())));
    if(!inlinePopup->rect().contains(inlinePopup->mapFromGlobal(global))){finish(false);return;}
    const auto before=volume->value();
    QWheelEvent covered(local,global,QPoint(),QPoint(0,a),Qt::NoButton,Qt::NoModifier,Qt::NoScrollPhase,false,Qt::MouseEventNotSynthesized,mouse);
    covered.ignore();QApplication::sendEvent(volume,&covered);
    if(!covered.isAccepted()||volume->value()!=before){finish(false);return;}
    auto* scroll=inlinePopup->findChild<QScrollArea*>();
    if(!scroll){finish(false);return;}
    auto* scrollBar=scroll->verticalScrollBar();auto* viewport=scroll->viewport();
    auto boundary=[&](int angle){const auto at=viewport->rect().center();QWheelEvent e(at,viewport->mapToGlobal(at),QPoint(),QPoint(0,angle),Qt::NoButton,Qt::NoModifier,Qt::NoScrollPhase,false,Qt::MouseEventNotSynthesized,mouse);e.ignore();QApplication::sendEvent(viewport,&e);};
    scrollBar->setValue(scrollBar->maximum());boundary(-a);
    if(scrollBar->value()!=scrollBar->maximum()||volume->value()!=before){finish(false);return;}
    scrollBar->setValue(scrollBar->minimum());boundary(a);
    if(scrollBar->value()!=scrollBar->minimum()||volume->value()!=before){finish(false);return;}
    closeInline();fprintf(stderr,"WHEEL_NESTED_FENCE PASS covered slider and both scroll bounds\n");
    step=3;return;
   }
   if(step==1){
    const int detent=qRound(120.0*expected/1000000.),wire=detent*20;
    if(midpoint&&!upMid){
     if(testWheelAngle<detent*2)return;
     if(testWheelAngle!=detent*2||volume->value()!=10){finish(false);return;}
     upMid=true;fprintf(stderr,"WHEEL_NATIVE_MID up angle=%d volume=10\n",detent*2);return;
    }
    if(testWheelAngle<wire)return;
    if(testWheelAngle!=wire||volume->value()!=100){finish(false);return;}
    fprintf(stderr,"WHEEL_READY down20 angle=%d volume=100\n",wire);step=2;return;
   }
   if(step==2){
    const int detent=qRound(120.0*expected/1000000.);
    if(midpoint&&!downMid){
     if(testWheelAngle>detent*18)return;
     if(testWheelAngle!=detent*18||volume->value()!=90){finish(false);return;}
     downMid=true;fprintf(stderr,"WHEEL_NATIVE_MID down angle=%d volume=90\n",detent*18);return;
    }
    if(testWheelAngle>0)return;
    if(testWheelAngle!=0||volume->value()!=0){finish(false);return;}
    fprintf(stderr,"WHEEL_NATIVE_RETURN angle=0 volume=0\n");step=3;
   }
   if(step==3){
    if(expected==1000000||qEnvironmentVariableIntValue("MYVID_WHEEL_TEST_NATIVE_ONLY")==1){finish(true);return;}
    // Only the real compositor may change its live wheel factor.
    fprintf(stderr,"WHEEL_READY live3.3\n");
    phaseAt=clock->elapsed();step=4;return;
   }
   if(step==4){
    auto probe=event(120,0);
    if(physicalWheel.multiplier(&probe)!=3300000){if(clock->elapsed()-phaseAt>2000)finish(false);return;}
    changeVolume(0);testWheelAngle=0;
    for(int a:{1,8,41,95,251})send(video,a,0);
    if(volume->value()!=5||testWheelAngle!=396){finish(false);return;}
    send(video,120,70,Qt::ScrollUpdate);
    if(volume->value()!=10){finish(false);return;}
    send(video,0,20,Qt::ScrollUpdate);
    finish(volume->value()==11);
   }
  });check->start(25);
 }
 void queueSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"){QCoreApplication::exit(86);return;}
  const auto url=qEnvironmentVariable("MYVID_QUEUE_TEST_URL");
  if(url.isEmpty()){QCoreApplication::exit(86);return;}
  changeVolume(5);
  if(qEnvironmentVariableIsSet("MYVID_QUEUE_FIRST_TEST")){
   // No event loop turn yet. A rejected replacement must not cancel
   // the pending display and a stop must retire its delayed callback.
   open(url);
   if(video||!openingDisplay||openSources({QString()})||enqueueSources({QString()})||!openingDisplay){QCoreApplication::exit(86);return;}
   cmd("stop");
   if(video||openingDisplay){QCoreApplication::exit(86);return;}
   open(url);
   if(video||!openingDisplay){QCoreApplication::exit(86);return;}
   auto check=new QTimer(this);
   connect(check,&QTimer::timeout,this,[this,url]{
    if(!video||video->actualSwaps()<3||!loadedSerial()||playlistSnapshot.isEmpty())return;
    // The demux path belongs to the RAM transport. The playlist keeps
    // the public URL that was actually admitted.
    const bool ok=!openingDisplay&&video->presentationDemand()&&playlistSnapshot.size()==1
        &&playlistSnapshot[0].toObject()["title"]==url;
    fprintf(stderr,"FIRST_REMOTE %s swaps=%llu\n",ok?"PASS":"FAIL",static_cast<unsigned long long>(video->actualSwaps()));
    QCoreApplication::exit(ok?0:86);
   });
   check->start(25);
   QTimer::singleShot(12000,this,[]{QCoreApplication::exit(86);});
   return;
  }
  open(file);
  auto check=new QTimer(this);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();
  auto child=new QProcess(this);
  connect(check,&QTimer::timeout,this,[this,check,elapsed,child,url,file,step=0,original=quint64{},initial=0.,surface=static_cast<Video*>(nullptr),duplicateAt=qint64{}]() mutable{
   auto finish=[&](bool ok){fprintf(stderr,"QUEUE_SELFTEST %s step=%d elapsed=%lld count=%s pathMatch=%d serial=%llu/%llu pause=%s time=%s status=%s\n",ok?"PASS":"FAIL",step,static_cast<long long>(elapsed->elapsed()),qPrintable(get("playlist-count")),get("path")==file,static_cast<unsigned long long>(loadedSerial()),static_cast<unsigned long long>(original),qPrintable(get("pause")),qPrintable(get("time-pos")),qPrintable(get("status")));check->stop();QCoreApplication::exit(ok?0:87);};
   if(elapsed->elapsed()>8500){finish(false);return;}
   if(step==0){
    if(!loadedSerial()||!video||video->presentedFrames()<2||get("time-pos").toDouble()<.2||!mediaBus||!mediaBus->ownsQueue)return;
    original=loadedSerial();initial=get("time-pos").toDouble();surface=video;
    QMimeData invalid;invalid.setText("ordinary prose and an invalid https:// link");
    QMimeData local;local.setUrls({QUrl::fromLocalFile(file)});
    QMimeData signedUrl;signedUrl.setText("https://example.com/a?sig=x%2Fy&amp=y");
    if(!clipboardSources(&invalid).isEmpty()||clipboardSources(&local)!=QStringList{file}||clipboardSources(&signedUrl)!=QStringList{signedUrl.text()}){finish(false);return;}
    {
     QScopedValueRollback<const QMimeData*> source(selftestClipboard,&invalid);
     QKeyEvent invalidPaste(QEvent::KeyPress,Qt::Key_V,Qt::ControlModifier);
     QApplication::sendEvent(video,&invalidPaste);
    }
    if(inlinePopup){finish(false);return;}
    // Rejected admissions must not alter the current UI transaction.
    const auto oldStatus=status->text();const auto oldTicket=seekView().requestedTicket;
    auto invalidUtf16=QStringLiteral("/tmp/");invalidUtf16.append(QChar(0xd800));
    if(openSources(QStringList{"ordinary prose"})||openSources(QStringList{invalidUtf16})||
       status->text()!=oldStatus||seekView().requestedTicket!=oldTicket||
       !mediaBus->openUri||mediaBus->openUri("ordinary prose")!=-1||
       mediaBus->openUri("file://remote/tmp/never-open")!=-1||
       !mediaBus->enqueue||mediaBus->enqueue({url,"not a URL"})!=-1){finish(false);return;}
    {
     QMimeData malformed;malformed.setData("text/uri-list","file://remote/tmp/never-open");
     malformed.setText(url);
     QScopedValueRollback<const QMimeData*> source(selftestClipboard,&malformed);
     paste();
     const auto* field=inlinePopup?inlinePopup->findChild<QPlainTextEdit*>():nullptr;
     if(!field||!field->toPlainText().isEmpty()){finish(false);return;}
     closeInline();
    }
    // Reject arbitrary/mixed text and Move-only local input at the actual
    // native video receiver. A rejected drop must not replace this queue.
    QMimeData mixed;mixed.setText(url+" ordinary prose");
    for(const auto* invalidDrop:{&invalid,&mixed}){
     QDropEvent bad(QPointF(10,10),Qt::CopyAction,invalidDrop,Qt::LeftButton,Qt::NoModifier);
     QApplication::sendEvent(video,&bad);if(bad.isAccepted()){finish(false);return;}
    }
    QDropEvent moveOnly(QPointF(10,10),Qt::MoveAction,&local,Qt::LeftButton,Qt::ShiftModifier);
    QApplication::sendEvent(videoHost,&moveOnly);if(moveOnly.isAccepted()){finish(false);return;}
    QMimeData multiple;multiple.setText(url+"\n"+url+" "+url+"?second=1");
    if(clipboardSources(&multiple)!=QStringList{url,url+"?second=1"}){finish(false);return;}
    {
     QScopedValueRollback<const QMimeData*> source(selftestClipboard,&multiple);
     QKeyEvent pasteKey(QEvent::KeyPress,Qt::Key_V,Qt::ControlModifier);
     QApplication::sendEvent(video,&pasteKey);
    }
    if(inlinePopup){finish(false);return;}
    // A duplicate remote drop is non-destructive and reports Copy even
    // if Shift proposes Move; the actor deduplicates this exact source.
    QMimeData remoteDrop;remoteDrop.setUrls({QUrl(url)});
    QDragEnterEvent enter(QPoint(10,10),Qt::CopyAction|Qt::MoveAction,&remoteDrop,Qt::LeftButton,Qt::ShiftModifier);
    QApplication::sendEvent(videoHost,&enter);
    QDropEvent drop(QPointF(10,10),Qt::CopyAction|Qt::MoveAction,&remoteDrop,Qt::LeftButton,Qt::ShiftModifier);
    QApplication::sendEvent(videoHost,&drop);
    if(!enter.isAccepted()||enter.dropAction()!=Qt::CopyAction||!drop.isAccepted()||drop.dropAction()!=Qt::CopyAction){finish(false);return;}
    step=1;return;
   }
   if(loadedSerial()!=original||video!=surface||get("path")!=file||get("pause")=="yes"||!isVisible()){finish(false);return;}
   if(step==1&&get("playlist-count")=="3"){
    // Duplicate submission through the actual popup as well as D-Bus must
    // leave current playback and queue untouched.
    QMimeData third;third.setText(url+"?third=1");
    {
     QScopedValueRollback<const QMimeData*> source(selftestClipboard,&third);
     QKeyEvent dialogKey(QEvent::KeyPress,Qt::Key_V,Qt::ControlModifier|Qt::ShiftModifier);
     QApplication::sendEvent(video,&dialogKey);
    }
    auto* editor=inlinePopup?inlinePopup->findChild<QPlainTextEdit*>():nullptr;auto* buttons=inlinePopup?inlinePopup->findChild<QDialogButtonBox*>():nullptr;
    if(!editor||!buttons||editor->toPlainText()!=url+"?third=1"){finish(false);return;}
    step=3;duplicateAt=elapsed->elapsed();return;
   }
   if(step==3&&elapsed->elapsed()-duplicateAt>400){
    if(get("playlist-count")!="3"||!inlinePopup){finish(false);return;}
    auto* editor=inlinePopup->findChild<QPlainTextEdit*>();auto* buttons=inlinePopup->findChild<QDialogButtonBox*>();
    if(!editor||!buttons){finish(false);return;}
    editor->setPlainText(url);for(auto* b:buttons->buttons())if(buttons->buttonRole(b)==QDialogButtonBox::AcceptRole){b->click();break;}
    child->start(QCoreApplication::applicationFilePath(),{url});duplicateAt=elapsed->elapsed();step=2;return;
   }
   if(step==2&&child->state()==QProcess::NotRunning&&elapsed->elapsed()-duplicateAt>400){
    int windows=0;for(auto* w:QApplication::topLevelWidgets())windows+=w->isVisible();
    finish(child->exitStatus()==QProcess::NormalExit&&child->exitCode()==0&&windows==1&&get("time-pos").toDouble()>initial&&playlistSnapshot.size()==3&&playlistSnapshot[1].toObject()["title"]==url&&playlistSnapshot[2].toObject()["title"]==url+"?second=1");
   }
  });check->start(25);
 }
 bool verifyCascades(){
  for(bool fromRight:{false,true}){
   contextMenu(videoHost->mapToGlobal(QPoint(fromRight?videoHost->width()-8:8,videoHost->height()/2)));
   QPointer<QWidget> parent=inlinePopup;if(!parent||popupStack.size()!=1)return false;
   auto row=[&](const QString& label){for(auto button:parent->findChildren<QPushButton*>())if(button->text()==label)return button;return static_cast<QPushButton*>(nullptr);};
   const auto audio=row(tr("Audio track")),vid=row(tr("Video track"));
   if(!audio||!vid||row(tr("Theme")))return false;
   QPointer<QWidget> previous;
   for(auto source:{audio,vid,audio}){
    source->click();
    auto child=inlinePopup;
    if(!child||popupStack.size()!=2||!child->property("myvidCascade").toBool()||activeCascade!=source||!source->property("myvidCascadeOpen").toBool()||parent->geometry().intersects(child->geometry())||
      !videoHost->rect().contains(parent->geometry())||!videoHost->rect().contains(child->geometry())||(previous&&previous->isVisible())){
      fprintf(stderr,"cascade %s stack=%lld parent=%d,%d %dx%d child=%d,%d %dx%d host=%dx%d oldVisible=%d\n",qPrintable(source->text()),static_cast<long long>(popupStack.size()),parent->x(),parent->y(),parent->width(),parent->height(),child?child->x():-1,child?child->y():-1,child?child->width():0,child?child->height():0,videoHost->width(),videoHost->height(),int(previous&&previous->isVisible()));return false;
    }
    const bool left=child->geometry().right()<parent->geometry().left();
    if(left!=fromRight){fprintf(stderr,"cascade wrong side %s left=%d expected=%d\n",qPrintable(source->text()),int(left),int(fromRight));return false;}
    previous=child;
   }
   if(const auto dir=qEnvironmentVariable("MYVID_LAYOUT_SCREENSHOTS_DIR");!dir.isEmpty())grab().save(QDir(dir).filePath(QString("menu-%1-%2.png").arg(videoHost->width()).arg(fromRight?"left":"right")));
   auto first=inlinePopup->findChild<QPushButton*>();if(!first)return false;
   QKeyEvent back(QEvent::KeyPress,Qt::Key_Left,Qt::NoModifier);QApplication::sendEvent(first,&back);
   if(inlinePopup!=parent||popupStack.size()!=1||activeCascade)return false;
   QKeyEvent enter(QEvent::KeyPress,Qt::Key_Right,Qt::NoModifier);QApplication::sendEvent(audio,&enter);
   if(popupStack.size()!=2||activeCascade!=audio)return false;
   closeInline();
  }
  return true;
 }
 bool verifyStablePanel(){
  const auto before=bar->geometry();const auto text=status->text();const bool restart=!restartButton->isHidden();
  const auto original=get("media-title");properties.set("media-title",QStringLiteral("A deliberately long title & subtitle").repeated(40));positionBar();
  if(bar->geometry()!=before){fprintf(stderr,"long title changed bar %d -> %d\n",before.height(),bar->height());properties.set("media-title",original);return false;}
  properties.set("media-title",original);positionBar();
  for(const auto& state:{tr("Seeking…"),tr("Opening…"),tr("Connection failed; restart required. A long diagnostic must not move the transport.")}){
   setStatus(state);restartButton->setVisible(state.startsWith(tr("Connection failed")));placeOsd();positionBar();
   if(bar->geometry()!=before||!osdHost->isVisible()||bar->isAncestorOf(status)){fprintf(stderr,"status changed bar %d -> %d overlay=%d\n",before.height(),bar->height(),int(osdHost->isVisible()));return false;}
  }
  setStatus(text);restartButton->setVisible(restart);placeOsd();positionBar();return bar->geometry()==before;
 }
 bool verifyTextControlHover(QPushButton* button){
  videoHost->setFocus(Qt::OtherFocusReason);
  const bool prior=button->testAttribute(Qt::WA_UnderMouse);button->setAttribute(Qt::WA_UnderMouse,false);
  const auto before=button->grab().toImage().convertToFormat(QImage::Format_ARGB32_Premultiplied);button->setAttribute(Qt::WA_UnderMouse,true);
  const auto after=button->grab().toImage().convertToFormat(QImage::Format_ARGB32_Premultiplied);button->setAttribute(Qt::WA_UnderMouse,prior);
  if(before.size()!=after.size()||before==after||button->cursor().shape()!=Qt::PointingHandCursor||button->focusPolicy()==Qt::NoFocus){fprintf(stderr,"hover absent or input invalid for %s\n",qPrintable(button->objectName()));return false;}
  for(int y=0;y<before.height();++y)for(int x=0;x<before.width();++x){
   const auto a=before.pixel(x,y),b=after.pixel(x,y);
   if(std::max({qAbs(qRed(a)-qRed(b)),qAbs(qGreen(a)-qGreen(b)),qAbs(qBlue(a)-qBlue(b)),qAbs(qAlpha(a)-qAlpha(b))})>70){fprintf(stderr,"hover not subtle for %s at %d,%d\n",qPrintable(button->objectName()),x,y);return false;}
  }return true;
 }
 void systemThemeSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"){QCoreApplication::exit(88);return;}
  const bool fallback=qEnvironmentVariable("MYVID_SYSTEM_THEME_TEST")=="fallback";
  const bool icons=qEnvironmentVariable("MYVID_TEST_SYSTEM_ICONS")=="1";
  const auto nativeIcon=qApp->property("myvidTestNativeIconTheme");
  if(icons&&(!nativeIcon.isValid()||QIcon::themeName()!="breeze-dark")){fprintf(stderr,"SYSTEM_THEME initial icons mismatch: %s\n",qPrintable(QIcon::themeName()));QCoreApplication::exit(97);return;}
  const QColor first(30,45,85),second(231,235,239),text(28,33,39);
  if((qApp->palette().color(QPalette::Window)==first)!=fallback){fprintf(stderr,"SYSTEM_THEME initial authority mismatch\n");QCoreApplication::exit(97);return;}
  // This self-test observes actual asynchronous config delivery in its own
  // fixture directory. Never make a single timer sample a false deadline.
  const auto config=QStandardPaths::writableLocation(QStandardPaths::GenericConfigLocation);
  const QString runtime=qEnvironmentVariable("XDG_RUNTIME_DIR");
  if(runtime.isEmpty()||!QDir::cleanPath(config).startsWith(QFileInfo(runtime).absolutePath()+"/")){QCoreApplication::exit(97);return;}
  const auto path=QDir(config).filePath("kdeglobals");
  // Shared SystemPalette accepts only complete, valid KDE role sets. Keep this
  // fixture representative of a real scheme; prove malformed schemes remain
  // rejected rather than relaxing the shared authority contract.
  const QByteArray nextScheme=fallback?
   "[Colors:Window]\nBackgroundNormal=231,235,239\nForegroundNormal=28,33,39\n"
   "[Colors:View]\nBackgroundNormal=245,246,247\nForegroundNormal=28,33,39\n"
   "[Colors:Button]\nBackgroundNormal=221,226,231\nForegroundNormal=28,33,39\n"
   "[Colors:Selection]\nBackgroundNormal=78,112,148\nForegroundNormal=255,255,255\n":
   "[Colors:Window]\nBackgroundNormal=11,22,33\nForegroundNormal=255,255,255\n"
   "[Colors:View]\nBackgroundNormal=21,32,43\nForegroundNormal=255,255,255\n"
   "[Colors:Button]\nBackgroundNormal=31,42,53\nForegroundNormal=255,255,255\n"
   "[Colors:Selection]\nBackgroundNormal=147,65,32\nForegroundNormal=255,255,255\n";
  QByteArray invalid=nextScheme;
  invalid.replace(fallback?"245,246,247":"21,32,43","256,0,0");
  for(const auto& bytes:{QByteArray("[Colors:Window]\nBackgroundNormal=30,45,85\nForegroundNormal=245,245,245\n"),invalid}){
   QTemporaryFile fixture(QDir(config).filePath("myvid-invalid-palette-XXXXXX"));
   if(!fixture.open()||fixture.write(bytes)!=bytes.size()||!fixture.flush()){QCoreApplication::exit(97);return;}
   fixture.close();
   if(smallthingz::SystemPalette::read(fixture.fileName(),qApp->palette()).has_value()){
    fprintf(stderr,"SYSTEM_THEME invalid palette accepted\n");QCoreApplication::exit(97);return;
   }
  }
  fprintf(stderr,"SYSTEM_THEME invalid partial and complete malformed palettes rejected\n");
  changeVolume(5);open(file);auto check=new QTimer(this);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();
  auto observer=new QFileSystemWatcher(check);
  if(!observer->addPath(config)||(QFileInfo(path).isFile()&&!observer->addPath(path))){check->deleteLater();QCoreApplication::exit(97);return;}
  auto expected=std::make_shared<QByteArray>();auto receipts=std::make_shared<quint64>(0);
  auto observed=[observer,path,expected,receipts,elapsed](const QString&){
   QFile file(path);
   if(!expected->isEmpty()&&file.open(QIODevice::ReadOnly)&&file.size()==expected->size()&&file.readAll()==*expected){
    ++*receipts;fprintf(stderr,"SYSTEM_THEME_CONFIG_EVENT t=%lld receipts=%llu\n",static_cast<long long>(elapsed->elapsed()),static_cast<unsigned long long>(*receipts));
   }
   if(QFileInfo(path).isFile()&&!observer->files().contains(path))observer->addPath(path);
  };
  connect(observer,&QFileSystemWatcher::fileChanged,check,observed);connect(observer,&QFileSystemWatcher::directoryChanged,check,observed);
  connect(check,&QTimer::timeout,this,[this,check,elapsed,fallback,icons,nativeIcon,second,text,path,nextScheme,expected,receipts,step=0,changedAt=qint64{},observedBefore=quint64{},pendingLogged=false,barChanged=false,popupChanged=false,panel=QPointer<QWidget>{},oldBar=QImage{},oldPopup=QImage{}]()mutable{
   auto finish=[&](bool ok){fprintf(stderr,"SYSTEM_THEME %s mode=%s step=%d\n",ok?"PASS":"FAIL",fallback?"standalone":"native",step);check->stop();QCoreApplication::exit(ok?0:97);};
   auto report=[&](const char* event){
    const auto tint=frostTint(qApp->palette());
    fprintf(stderr,"SYSTEM_THEME %s step=%d elapsed=%lld palette=%s barText=%s popupText=%s tint=%s/%d icons=%s changed=%d/%d samePanel=%d configEvents=%llu\n",event,step,static_cast<long long>(elapsed->elapsed()-changedAt),qPrintable(qApp->palette().color(QPalette::Window).name()),qPrintable(bar->palette().color(QPalette::WindowText).name()),qPrintable(panel?panel->palette().color(QPalette::WindowText).name():QStringLiteral("none")),qPrintable(tint.name()),tint.alpha(),qPrintable(QIcon::themeName()),barChanged,popupChanged,int(panel&&inlinePopup==panel),static_cast<unsigned long long>(*receipts-observedBefore));
   };
   if(elapsed->elapsed()>10000){report("deadline");finish(false);return;}
   if(step==0){
    if(!loadedSerial()||!video||video->actualSwaps()<2)return;
    reveal();showMenuPanel(subtitleMenu(),controlAnchor(subButton));panel=inlinePopup;if(!panel){finish(false);return;}
    oldBar=bar->grab().toImage();oldPopup=panel->grab().toImage();
    // In a standalone session use the real atomic settings replacement.
    // In a native-platform session, a Qt palette notification must flow
    // through every already-open widget; stale KDE settings are ignored.
    QSaveFile settings(path);
    QByteArray palette=nextScheme;
    if(icons)palette.append("[Icons]\nTheme=breeze\n");
    *expected=palette;observedBefore=*receipts;
    if(!settings.open(QIODevice::WriteOnly)||settings.write(palette)!=palette.size()||!settings.commit()){finish(false);return;}
    if(!fallback){auto p=qApp->palette();p.setColor(QPalette::Window,second);p.setColor(QPalette::WindowText,text);p.setColor(QPalette::Highlight,QColor(78,112,148));qApp->setPalette(p);}
    step=1;changedAt=elapsed->elapsed();return;
   }
   if(elapsed->elapsed()-changedAt<400)return;
   if(!panel||inlinePopup!=panel){report("lost-panel");finish(false);return;}
   const auto tint=frostTint(qApp->palette());
   // Window is transparent on the actual frost widgets by design. Test
   // inherited roles and the opaque source palette/tint before pixel grabs.
   const bool rolesReady=qApp->palette().color(QPalette::Window)==second&&bar->palette().color(QPalette::WindowText)==text&&panel->palette().color(QPalette::WindowText)==text&&
      tint.red()==second.red()&&tint.green()==second.green()&&tint.blue()==second.blue()&&tint.alpha()==148;
   const bool iconsReady=!icons||(step==1?QIcon::themeName()=="breeze":
      QIcon::themeName()==nativeIcon.toString()&&QIcon::themeName()!="myvid-invalid-fixture-theme");
   if(!rolesReady||!iconsReady||*receipts<=observedBefore){
    if(!pendingLogged){report("pending");pendingLogged=true;}return;
   }
   barChanged=oldBar!=bar->grab().toImage();popupChanged=oldPopup!=panel->grab().toImage();
   if(!barChanged||!popupChanged){if(!pendingLogged){report("pending-pixels");pendingLogged=true;}return;}
   report("ready");
   if(icons&&step==1){
    QSaveFile settings(path);
    const QByteArray data=nextScheme+"[Icons]\nTheme=myvid-invalid-fixture-theme\n";
    *expected=data;observedBefore=*receipts;
    if(!settings.open(QIODevice::WriteOnly)||settings.write(data)!=data.size()||!settings.commit()){finish(false);return;}
    step=2;changedAt=elapsed->elapsed();pendingLogged=false;return;
   }
   closeInline();auto menu=optionsMenu();const auto actions=menu->actions();const bool overridePresent=std::any_of(actions.begin(),actions.end(),[](QAction* a){return a->text()==tr("Theme");});delete menu;
   finish(!overridePresent&&video->testPresentation());
  });check->start(25);
 }
 void extremeLayoutSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"){QCoreApplication::exit(88);return;}
  changeVolume(5);open(file);auto check=new QTimer(this);auto clock=std::make_shared<QElapsedTimer>();clock->start();
  connect(check,&QTimer::timeout,this,[this,check,clock,index=-1,at=qint64{},swaps=quint64{},retained=QPointer<QWidget>{}]()mutable{
   const std::array<QSize,6> sizes{QSize(320,180),QSize(320,700),QSize(1100,180),QSize(480,480),QSize(1100,700),QSize(320,180)};
   auto fail=[&](const char* what){fprintf(stderr,"EXTREME_LAYOUT FAIL index=%d host=%dx%d %s\n",index,videoHost->width(),videoHost->height(),what);check->stop();QCoreApplication::exit(96);};
   if(clock->elapsed()>20000){fail("timeout");return;}
   if(index<0){if(!loadedSerial()||!video||video->actualSwaps()<2)return;index=0;swaps=video->actualSwaps();resize(sizes[0]);at=clock->elapsed();return;}
   // A Wayland resize can briefly suspend presentation after the last swap.
   // placeOsd and positionBar intentionally do nothing while unexposed.
   if(!visualExposed||clock->elapsed()-at<250||video->actualSwaps()<=swaps)return;
   if(videoHost->size()!=sizes[index]){fail("requested geometry not delivered");return;}
   if(inlinePopup){fail("resize left a stale popup");return;}
   reveal();positionBar();bar->layout()->activate();
   auto inside=[&](QWidget* w){return w&&w->isVisible()&&videoHost->rect().contains(QRect(w->mapTo(videoHost,QPoint()),w->size()));};
   if(!inside(bar)||!verifyStablePanel()||seek->width()<30||(sizes[index].width()==320&&!compactTransport)||(sizes[index].width()>=1100&&compactTransport)){fail("transport extent or status stability");return;}
   QList<QWidget*> controls;for(auto* b:bar->findChildren<QAbstractButton*>())controls.append(b);
   controls.append(volume);controls.append(seek);controls.append(time);
   if(controls.size()<15){fail("missing transport control");return;}
   for(int i=0;i<controls.size();++i){
    auto* a=controls[i];if(!inside(a)){fail("clipped transport control");return;}
    const QRect r(a->mapTo(videoHost,QPoint()),a->size());
    for(int j=0;j<i;++j){auto* b=controls[j];if(r.intersects(QRect(b->mapTo(videoHost,QPoint()),b->size()))){fail("overlapping transport controls");return;}}
   }
   setStatus(tr("Connection failed; restart required. ")+QString(320,'x'));restartButton->show();placeOsd();
   if(!inside(osdHost)||!inside(restartButton)){fail("restart/status clipped");return;}setStatus({});restartButton->hide();placeOsd();
   auto popup=[&](){
    auto* pop=inlinePopup.data();if(!inside(pop))return false;if(pop->layout())pop->layout()->activate();
    for(auto* child:pop->findChildren<QWidget*>()){
     if(!child->isVisibleTo(pop)||!(qobject_cast<QAbstractButton*>(child)||qobject_cast<QAbstractSpinBox*>(child)||qobject_cast<QLineEdit*>(child)||qobject_cast<QPlainTextEdit*>(child)||qobject_cast<QAbstractItemView*>(child)||qobject_cast<QSlider*>(child)))continue;
     for(auto* parent=child->parentWidget();parent&&parent!=pop;parent=parent->parentWidget())
      if(auto* scroll=qobject_cast<QScrollArea*>(parent))scroll->ensureWidgetVisible(child,2,2);
     if(child->visibleRegion().isEmpty()||!videoHost->rect().intersects(QRect(child->mapTo(videoHost,QPoint()),child->size())))return false;
    }
    return true;
   };
   queue();if(!popup()){fail("queue");return;}closeInline();
   paste();if(!popup()){fail("paste");return;}closeInline();
   adjustments();if(!popup()){fail("adjustments");return;}closeInline();
   subtitles();if(!popup()){fail("subtitle search");return;}
   if(index==0)retained=subtitleSearchPanel;
   if(!retained||retained!=subtitleSearchPanel||inlinePopup!=retained||retained->findChildren<QScrollArea*>("myvidOverflow",Qt::FindDirectChildrenOnly).size()>1){fail("retained subtitle panel identity");return;}
   for(auto name:{"subtitleQuery","subtitleMovieHash","subtitleIncludeHash"}){
    auto* child=retained->findChild<QWidget*>(name);if(!child){fail("missing retained subtitle control");return;}
    if(auto* scroll=retained->findChild<QScrollArea*>("myvidOverflow",Qt::FindDirectChildrenOnly)){
     scroll->ensureWidgetVisible(child,2,2);
     if(!scroll->viewport()->rect().contains(QRect(child->mapTo(scroll->viewport(),QPoint()),child->size()))){fail("clipped retained subtitle control");return;}
    }else if(!retained->rect().contains(QRect(child->mapTo(retained,QPoint()),child->size()))){fail("clipped subtitle control");return;}
    if(!inside(child)){fail("subtitle control outside host");return;}
   }
   closeInline();
   subtitleSettings();if(!popup()){fail("subtitle appearance");return;}
   auto* font=inlinePopup->findChild<QPushButton*>("subtitleFontPicker");if(!font){fail("font control");return;}font->click();
   if(popupStack.size()!=2||!popup()){fail("nested font picker");return;}closeInline();
   showMenuPanel(subtitleMenu(),controlAnchor(subButton));if(!popup()){fail("subtitle timing menu");return;}closeInline();
   if(!verifyCascades()){fail("context cascades");return;}
   if(!video->testPresentation()){fail("actual framebuffer/history");return;}
   fprintf(stderr,"EXTREME_LAYOUT geometry=%dx%d compact=%d bar=%d swaps=%llu\n",videoHost->width(),videoHost->height(),compactTransport,bar->height(),static_cast<unsigned long long>(video->actualSwaps()));
   if(++index==int(sizes.size())){fprintf(stderr,"EXTREME_LAYOUT PASS\n");check->stop();QCoreApplication::exit(0);return;}
   // An in-flight popup must never retain out-of-canvas blur/click regions.
   queue();swaps=video->actualSwaps();resize(sizes[index]);at=clock->elapsed();
  });check->start(25);
 }
 void layoutSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"){QCoreApplication::exit(88);return;}
  changeVolume(5);open(file);auto check=new QTimer(this);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();
  connect(check,&QTimer::timeout,this,[this,check,elapsed,step=0,started=qint64{},pausedAt=0.]()mutable{
   auto finish=[&](bool ok){fprintf(stderr,"LAYOUT_SELFTEST %s step=%d width=%d wide=%d\n",ok?"PASS":"FAIL",step,videoHost->width(),wideTitle);check->stop();QCoreApplication::exit(ok?0:89);};
   if(elapsed->elapsed()>11000){finish(false);return;}
   if(step==0){if(!loadedSerial()||!video||video->presentedFrames()<2)return;
    // Removing duplicate controls reduced the width threshold; test a
    // genuinely narrow now-fit transport rather than the former 620px.
    resize(480,480);step=1;started=elapsed->elapsed();return;}
   if(step==1){if(elapsed->elapsed()-started<250)return;positionBar();
    if(wideTitle||metaRow->indexOf(titleLabel)<0||controlRow->indexOf(titleLabel)>=0){fprintf(stderr,"narrow title layout failed\n");finish(false);return;}
    if(!verifyStablePanel()){fprintf(stderr,"narrow stable panel failed\n");finish(false);return;}
    if(!verifyCascades()){fprintf(stderr,"narrow cascade failed\n");finish(false);return;}
    if(!verifyTextControlHover(titleLabel)||!verifyTextControlHover(speedButton)){fprintf(stderr,"narrow hover failed\n");finish(false);return;}
    resize(1180,700);step=2;started=elapsed->elapsed();return;}
   if(step==2){if(elapsed->elapsed()-started<250)return;positionBar();
    if(!wideTitle||controlRow->indexOf(titleLabel)!=1||metaRow->indexOf(titleLabel)>=0||!verifyStablePanel()||!verifyCascades()||!verifyTextControlHover(titleLabel)||!verifyTextControlHover(speedButton)){finish(false);return;}
    PropertyCache cache;
    // Test the actual packed view: unused diagnostics do not become
    // QStrings, missing/evicted fields clear, raw bytes preserve Unicode.
    const QByteArray bytes("pathfiletime-pos12duration80counter9001unicodea\0\xe6\x96\x87",51);
    const std::array<UiProperty,5> records{{{0,4,4,4},{8,8,16,2},{18,8,26,2},{28,7,35,4},{39,7,46,5}}};
    UiPropertyView sample{};sample.valid=1;sample.text=bytes.constData();sample.properties=records.data();sample.count=records.size();
    cache.update(sample);
    if(cache.inserts()!=0||cache.get(QLatin1StringView("path"))!="file"||cache.get(QLatin1StringView("time-pos"))!="12"||cache.get(QLatin1StringView("duration"))!="80"){finish(false);return;}
    for(int i=0;i<100;++i){cache.invalidateView();cache.update(sample);if(cache.get(QLatin1StringView("path"))!="file"){finish(false);return;}}
    if(cache.inserts()!=3||cache.modified()!=0){finish(false);return;}
    cache.set(QStringLiteral("time-pos"),QStringLiteral("30"));
    const auto prior=cache.invalidateView();cache.restoreView(prior); // failed read leaves previous arena untouched
    if(cache.get(QLatin1StringView("counter"))!="9001"||cache.get(QLatin1StringView("time-pos"))!="30"){finish(false);return;}
    cache.invalidateView();
    const std::array<UiProperty,4> next{{records[0],records[1],records[3],records[4]}};
    sample.properties=next.data();sample.count=next.size();cache.update(sample);
    if(cache.get(QLatin1StringView("time-pos"))!="12"||!cache.get(QLatin1StringView("duration")).isEmpty()||cache.get(QLatin1StringView("unicode"))!=QString::fromUtf8("a\0\xe6\x96\x87",5)||cache.inserts()!=5){finish(false);return;}
    for(int i=0;i<300;++i){const auto key=QByteArray("unknown-")+QByteArray::number(i);if(!cache.get(QLatin1StringView(key)).isEmpty()){finish(false);return;}}
    if(cache.inserts()!=256){finish(false);return;}
    // A nested tick must not mutate the borrowed view; multiple nested
    // notifications coalesce into one deferred retry.
    {QScopedValueRollback<bool> busy(ticking,true);tick();tick();if(!tickPending){finish(false);return;}}
    tick();if(tickPending){finish(false);return;}
    if(stamp(3661)!="1:01:01"||timelineStamp(1.234,10)!="0:01.234"||timelineStamp(-.5,10)!="0:00.000"||timelineStamp(59.9996,59.9999)!="1:00.000"){finish(false);return;}
    setSpeed(20);presentationModel.setRemaining(false);updateTimes(30,120);
    if(time->text()!="0:30"||endTime->text()!="2:00"){finish(false);return;}
    endTime->click();updateTimes(30,120);
    if(endTime->text()!=QStringLiteral("−0:45")){finish(false);return;}
    // The actual player row must retain both equal clock widths and the
    // seek geometry across digits, total/remaining mode and playback rate.
    auto stableGeometry=[this]{if(bar->layout())bar->layout()->activate();return seek->geometry();};
    const auto equalClocks=[this]{return time->width()==endTime->width()&&time->font()==endTime->font()&&
      QFontMetricsF(time->font()).horizontalAdvance("1111")==QFontMetricsF(time->font()).horizontalAdvance("8888");};
    updateTimes(1,120);const auto shortGeometry=stableGeometry();const int shortWidth=time->width();
    for(double at:{2.,9.,10.,59.,60.,119.}){
     updateTimes(at,120);if(!equalClocks()||time->width()!=shortWidth||stableGeometry()!=shortGeometry){finish(false);return;}
    }
    endTime->click();updateTimes(30,120);if(endTime->text()!="2:00"||stableGeometry()!=shortGeometry){finish(false);return;}
    endTime->click();setSpeed(3);updateTimes(30,120);
    if(endTime->text()!=QStringLiteral("−5:00")||time->width()!=shortWidth||stableGeometry()!=shortGeometry){finish(false);return;}
    setSpeed(20);presentationModel.setRemaining(false);updateTimes(3599,7261);
    const auto longGeometry=stableGeometry();const int longWidth=time->width();
    if(time->text()!="00:59:59"||endTime->text()!="02:01:01"||!equalClocks()){finish(false);return;}
    updateTimes(3600,7261);if(time->text()!="01:00:00"||stableGeometry()!=longGeometry){finish(false);return;}
    endTime->click();updateTimes(3600,7261);
    if(endTime->text()!=QStringLiteral("−00:30:30")||time->width()!=longWidth||stableGeometry()!=longGeometry){finish(false);return;}
    updateTimes(30,120); // retain the pre-existing fixture's speed/mode
    titleLabel->click();if(!inlinePopup||!inlinePopup->findChild<QLabel*>()){finish(false);return;}closeInline();
    auto click=[&](QWidget* button,QPoint at){
     for(auto type:{QEvent::MouseButtonPress,QEvent::MouseButtonRelease}){
      QMouseEvent e(type,QPointF(at),button->mapToGlobal(at),Qt::LeftButton,type==QEvent::MouseButtonPress?Qt::LeftButton:Qt::NoButton,Qt::NoModifier);QApplication::sendEvent(button,&e);
     }
    };
    click(subButton,QPoint(2,2));if(!inlinePopup){finish(false);return;}
    const auto first=inlinePopup->geometry();
    auto rows=inlinePopup->findChildren<QPushButton*>();
    if(rows.isEmpty()||keyboardMenuRow){finish(false);return;}
    QKeyEvent down(QEvent::KeyPress,Qt::Key_Down,Qt::NoModifier);QApplication::sendEvent(rows.front(),&down);
    if(!keyboardMenuRow){finish(false);return;}closeInline();
    click(subButton,QPoint(subButton->width()-2,subButton->height()-2));
    if(!inlinePopup||inlinePopup->geometry()!=first){finish(false);return;}closeInline();
    speedButton->click();if(!inlinePopup){finish(false);return;}closeInline();
    subtitleSettings();if(const auto dir=qEnvironmentVariable("MYVID_LAYOUT_SCREENSHOTS_DIR");!dir.isEmpty()&&inlinePopup)grab().save(QDir(dir).filePath("subtitle-appearance.png"));auto fontButton=inlinePopup?inlinePopup->findChild<QPushButton*>("subtitleFontPicker"):nullptr;if(!fontButton){finish(false);return;}fontButton->click();
    if(popupStack.size()!=2||!inlinePopup->property("subtitleFontPanel").toBool()||!inlinePopup->findChild<QListView*>()){finish(false);return;}
    auto fontSearch=inlinePopup->findChild<QLineEdit*>();auto fontView=inlinePopup->findChild<QListView*>();if(!fontSearch||fontView->model()->rowCount()==0){finish(false);return;}
    auto item=fontView->model()->index(0,0);const auto family=item.data().toString();fontSearch->setText(family);QMetaObject::invokeMethod(fontSearch,"returnPressed");if(popupStack.size()!=1||fontButton->text()!=family){finish(false);return;}closeInline();
    cmd("set","pause","yes");step=3;return;}
   if(step==3){
    if(get("pause")!="yes")return;
    pausedAt=get("time-pos").toDouble();showMenuPanel(subtitleMenu(),controlAnchor(subButton));
    auto reset=inlinePopup?inlinePopup->findChild<QPushButton*>("subtitleDelayReset"):nullptr;
    if(!subtitleDelayControl||!reset||subtitleDelayControl->parentWidget()!=reset->parentWidget()||!subtitleDelayControl->isVisible()||!reset->isVisible()||subtitleDelayControl->geometry().right()>=reset->geometry().left()){finish(false);return;}
    if(const auto dir=qEnvironmentVariable("MYVID_LAYOUT_SCREENSHOTS_DIR");!dir.isEmpty())grab().save(QDir(dir).filePath("subtitle-timing.png"));
    subtitleDelayControl->setValue(.7);step=4;return;
   }
   if(step==4){
    if(qAbs(get("sub-delay").toDouble()-.7)>.001)return;
    if(get("pause")!="yes"||qAbs(get("time-pos").toDouble()-pausedAt)>.05||!inlinePopup){finish(false);return;}
    auto reset=inlinePopup->findChild<QPushButton*>("subtitleDelayReset");if(!reset){finish(false);return;}reset->click();step=5;return;
   }
   if(step==5){
    if(qAbs(get("sub-delay").toDouble())>.001)return;
    if(!subtitleDelayControl||subtitleDelayControl->value()!=0||get("pause")!="yes"||qAbs(get("time-pos").toDouble()-pausedAt)>.05){finish(false);return;}
    closeInline();showOsd(tr("Test feedback"));if(osdLabel->isHidden()||!osdTimer.isActive()){finish(false);return;}
    step=6;started=elapsed->elapsed();return;
   }
   if(step==6&&elapsed->elapsed()-started>1700)finish(osdLabel->isHidden()&&!osdTimer.isActive());
  });check->start(25);
 }
 void subtitleOutlinePrefsSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"||QA_ENV_SET("MYVID_TEST_NO_PREFS")){QCoreApplication::exit(84);return;}
  const bool read=qEnvironmentVariable("MYVID_OUTLINE_PREFS_READ")=="1";
  changeVolume(5);open(file);auto check=new QTimer(this);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();
  connect(check,&QTimer::timeout,this,[this,check,elapsed,read]{
   auto finish=[&](bool ok){fprintf(stderr,"SUBTITLE_OUTLINE_PREFS %s phase=%s width=%.1f background=%d\n",ok?"PASS":"FAIL",read?"read":"write",subtitleOutlineWidth,subtitleBgAlpha);check->stop();QCoreApplication::exit(ok?0:98);};
   if(elapsed->elapsed()>10000){finish(false);return;}
   if(!loadedSerial()||!video||video->actualSwaps()<2)return;
   if(subtitleOutlineWidth!=(read?0.:1.5)||subtitleBgAlpha!=91||subtitleForeground!=QColor("#aaddff")||subtitleBackground!=QColor("#123456")||subtitleOutlineColor!=Qt::black){finish(false);return;}
   subtitleSettings();if(!inlinePopup){finish(false);return;}
   auto* width=inlinePopup->findChild<QDoubleSpinBox*>("subtitleOutlineWidth");if(!width||width->value()!=subtitleOutlineWidth){finish(false);return;}
   if(read){finish(sampleSubtitle->outlineWidth()==0&&liveSubtitle->outlineWidth()==0);return;}
   width->setValue(3.5);if(sampleSubtitle->outlineWidth()!=3.5||liveSubtitle->outlineWidth()!=3.5||!subtitlePrefsTimer.isActive()){finish(false);return;}
   width->setValue(0);if(sampleSubtitle->outlineWidth()!=0||liveSubtitle->outlineWidth()!=0){finish(false);return;}
   // Exit before the debounce elapses: only current prefs must be flushed.
   finish(true);
  });check->start(25);
 }
 void prefsSelftest(const QString& file){
  const auto mode=qEnvironmentVariable("MYVID_PREFS_TEST");
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"||!controlPrefsEnabled()||(mode!="write"&&mode!="read")){QCoreApplication::exit(92);return;}
  auto check=new QTimer(this);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();
  const bool write=mode=="write";const int expectedSpeed=write?14:18,expectedVolume=write?35:67;
  const auto initial=controlModel.prefs();if(initial.speed!=expectedSpeed||initial.volume!=expectedVolume||initial.dirty||volume->value()!=expectedVolume){QCoreApplication::exit(93);return;}
  open(file);
  connect(check,&QTimer::timeout,this,[this,check,elapsed,write,step=0,serial=quint64{},savedBytes=QByteArray{},stamp=QDateTime{},changedAt=qint64{}]()mutable{
   auto finish=[&](bool ok){fprintf(stderr,"PREFS_SELFTEST %s step=%d speed=%d volume=%d backend=%s dirty=%d\n",ok?"PASS":"FAIL",step,controlModel.prefs().speed,controlModel.prefs().volume,qPrintable(get("volume")),int(controlModel.prefs().dirty));check->stop();QCoreApplication::exit(ok?0:93);};
   if(elapsed->elapsed()>9000){finish(false);return;}
   const auto prefs=controlModel.prefs();QSettings settings("myvid","myvid");const auto config=settings.fileName();
   auto contents=[&]{QFile f(config);return f.open(QIODevice::ReadOnly)?f.readAll():QByteArray();};
   if(step==0){
    if(!loadedSerial()||qAbs(get("speed").toDouble()-prefs.speed/10.)>.01)return;
    if(!write){finish(prefs.speed==18&&prefs.volume==67&&volume->value()==67&&prefs.dirty==0);return;}
    serial=loadedSerial();setSpeed(18);changeVolume(67);step=1;return;
   }
   if(step==1){
    if(controlPrefsTimer.isActive()||prefs.dirty)return;
    settings.sync();if(settings.value("speed").toInt()!=18||settings.value("volume").toInt()!=67){finish(false);return;}
    savedBytes=contents();stamp=QFileInfo(config).lastModified();
    // A->B->A inside a debounce period must not rewrite the file.
    setSpeed(19);changeVolume(68);setSpeed(18);changeVolume(67);
    if(controlPrefsTimer.isActive()||controlModel.prefs().dirty){finish(false);return;}
    changedAt=elapsed->elapsed();step=2;return;
   }
   if(step==2&&elapsed->elapsed()-changedAt>=350){
    if(contents()!=savedBytes||QFileInfo(config).lastModified()!=stamp){finish(false);return;}
    const auto second=qEnvironmentVariable("MYVID_PREFS_SECOND");if(second.isEmpty()){finish(false);return;}
    open(second);step=3;return;
   }
   if(step==3&&loadedSerial()!=serial&&loadedSerial()&&qAbs(get("speed").toDouble()-1.8)<.01){
    finish(prefs.speed==18&&prefs.volume==67&&volume->value()==67&&prefs.dirty==0);
   }
  });check->start(25);
 }
 void cachePressureSelftest(const QString& first){
  // Private opt-in fixture only. Use actual queue controls and the existing
  // restart button; no synthetic backend result or altered cache policy.
  const auto second=qEnvironmentVariable("MYVID_PRESSURE_NEXT"),receipt=qEnvironmentVariable("MYVID_PRESSURE_RESTART_RECEIPT");
  const QUrl a(first),b(second);
  const QFileInfo marker(receipt);
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"||
     qEnvironmentVariable("PULSE_SINK")!="myvid_null"||qEnvironmentVariableIntValue("MYVID_COMPRESSED_CACHE_MIB")!=16||
     a.scheme()!="http"||b.scheme()!="http"||a.host()!="127.0.0.1"||b.host()!=a.host()||
     a.port()<=0||b.port()!=a.port()||a.path()!="/one.ts"||b.path()!="/two.ts"||
     !a.userInfo().isEmpty()||!b.userInfo().isEmpty()||a.hasQuery()||b.hasQuery()||a.hasFragment()||b.hasFragment()||
     marker.fileName()!="myvid-cache-pressure-restart"||marker.exists()||
     QFileInfo(marker.absolutePath()).canonicalFilePath()!=QFileInfo(QDir::tempPath()).canonicalFilePath()){
   QCoreApplication::exit(97);return;
  }
  changeVolume(5);open(first);auto* check=new QTimer(this);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();
  connect(check,&QTimer::timeout,this,[this,check,elapsed,second,receipt,step=0,one=quint64{},two=quint64{},failed=quint64{},saved=0.,swaps=quint64{},freezeAt=qint64{}]()mutable{
   constexpr quint64 ahead=9ULL*1024*1024;
   auto pos=[this]{return get("time-pos").toDouble();};
   auto finish=[&](bool ok){fprintf(stderr,"CACHE_PRESSURE_GUI %s step=%d rows=%s row=%s restart=%s health=%s pause=%s ahead=%s saved=%.3f actual=%.3f serial=%llu\n",ok?"PASS":"FAIL",step,qPrintable(get("playlist-count")),qPrintable(get("playlist-pos")),qPrintable(get("restart-state")),qPrintable(get("cache-health")),qPrintable(get("pause")),qPrintable(get("cache-retained-ahead-bytes")),saved,pos(),static_cast<unsigned long long>(loadedSerial()));check->stop();QCoreApplication::exit(ok?0:97);};
   if(elapsed->elapsed()>35000){finish(false);return;}
   if(step==0){
    if(!loadedSerial()||!video||video->presentedFrames()<2||pos()<.25||get("playlist-pos")!="0")return;
    one=loadedSerial();cmd("set","pause","yes");step=1;return;
   }
   if(step==1){
    if(get("pause")!="yes"||get("cache-retained-ahead-bytes").toULongLong()<ahead)return;
    if(loadedSerial()!=one||get("cache-range-verified")=="yes"){finish(false);return;}
    saved=pos();swaps=video->actualSwaps();enqueue(second);step=2;return;
   }
   if(step==2){
    if(get("playlist-count")!="2")return;
    cmd("playlist-next","force");step=3;return;
   }
   if(step==3){
    if(!video||loadedSerial()==one||get("playlist-pos")!="1"||pos()<.25||video->actualSwaps()<=swaps)return;
    two=loadedSerial();cmd("set","pause","yes");step=4;return;
   }
   if(step==4){
    if(get("pause")!="yes"||get("cache-retained-ahead-bytes").toULongLong()<ahead)return;
    if(loadedSerial()!=two||get("cache-range-verified")=="yes"){finish(false);return;}
    cmd("playlist-prev","force");step=5;return;
   }
   if(step==5){
    if(get("playlist-pos")!="0"||get("restart-state")!="failed"||get("cache-health")!="restart-required")return;
    if(!loadedSerial()||loadedSerial()==two||qAbs(pos()-saved)>.1||!restartButton->isVisible()){finish(false);return;}
    failed=loadedSerial();saved=pos();freezeAt=elapsed->elapsed();
    cmd("set","pause","no");cmd("seek","5","relative");step=6;return;
   }
   if(step==6&&elapsed->elapsed()-freezeAt>=800){
    if(loadedSerial()!=failed||get("restart-state")!="failed"||get("pause")!="yes"||
       qAbs(pos()-saved)>.01||get("playlist-pos")!="0"||!restartButton->isVisible()){finish(false);return;}
    // The loopback server refuses any second GET until this exact
    // pre-click receipt exists; a silent auto-restart therefore fails.
    QFile marker(receipt);
    if(!marker.open(QIODevice::WriteOnly|QIODevice::NewOnly)||marker.write("restart-button\n")!=15||!marker.flush()){finish(false);return;}
    marker.close();restartButton->click();step=7;return;
   }
   if(step==7&&loadedSerial()!=failed&&get("restart-state").isEmpty()&&get("seek-outcome")=="presented"){
    const double actual=pos();finish(get("playlist-count")=="2"&&get("playlist-pos")=="0"&&get("pause")=="yes"&&
      !restartButton->isVisible()&&actual>=saved-.001&&actual-saved<.25);
   }
  });check->start(25);
 }
 void recoverySelftest(const QString& url){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"){QCoreApplication::exit(90);return;}
  changeVolume(5);open(url);auto check=new QTimer(this);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();
  connect(check,&QTimer::timeout,this,[this,check,elapsed,step=0,oldSerial=quint64{},target=0.]()mutable{
   auto finish=[&](bool ok){fprintf(stderr,"RECOVERY_SELFTEST %s step=%d target=%.3f actual=%.3f\n",ok?"PASS":"FAIL",step,target,get("time-pos").toDouble());check->stop();QCoreApplication::exit(ok?0:91);};
   if(elapsed->elapsed()>15000){finish(false);return;}
   if(step==0){if(!loadedSerial()||!video||video->presentedFrames()<2||get("time-pos").toDouble()<.25)return;
    QFile gate(qEnvironmentVariable("MYVID_RECOVERY_GATE"));if(!gate.open(QIODevice::WriteOnly)){finish(false);return;}gate.write("cut");gate.close();oldSerial=loadedSerial();step=1;return;}
   if(step==1){if(get("cache-health")!="restart-required")return;if(restartButton->isHidden()||bar->isHidden()){finish(false);return;}cmd("set","pause","yes");step=2;return;}
   if(step==2){if(get("pause")!="yes")return;target=get("time-pos").toDouble();restartButton->click();step=3;return;}
   if(step==3&&loadedSerial()>oldSerial&&get("restart-state").isEmpty()&&get("seek-outcome")=="presented"){
    const double actual=get("time-pos").toDouble();finish(restartButton->isHidden()&&get("pause")=="yes"&&actual>=target-.001&&actual-target<.15);}
  });check->start(25);
 }
 // Private no-media geometry fixture: the lower popup must tint only
 // the actual subtitle rectangle, including a size change at the same origin.
 void subtitleFootprintSelftest(){
  auto finish=[](bool ok){fprintf(stderr,"SUBTITLE_TINT_FOOTPRINT %s\n",ok?"PASS":"FAIL");QCoreApplication::exit(ok?0:94);};
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="offscreen"||
     !QA_ENV_SET("MYVID_TEST_NO_PREFS")||!get("path").isEmpty()||
     !visualExposed||!videoHost||!videoHost->isVisible()||videoHost->width()<320||videoHost->height()<180){finish(false);return;}
  closeInline();bar->hide();presentationModel.setPos(0);presentationModel.setScale(.75);
  auto panel=[&](bool preview){auto* widget=new QWidget(videoHost);widget->setAttribute(Qt::WA_DeleteOnClose);
   widget->resize(videoHost->size());if(preview)widget->setProperty("subtitleSettings",true);return widget;};
  auto* lower=panel(false);placePopup(lower,controlAnchor(nullptr));
  auto overlap=[&]{return lower->property("myvidTintOverlap").value<QRegion>();};
  if(!lower->isVisible()||!overlap().isEmpty()){finish(false);return;}
  auto* upper=panel(true);placePopup(upper,controlAnchor(nullptr),true);
  auto exact=[&]{return (QRegion(sampleSubtitle->geometry())&QRegion(lower->geometry())).translated(-lower->geometry().topLeft());};
  if(!sampleSubtitle->isVisible()||exact().isEmpty()||overlap()!=exact()){finish(false);return;}
  const auto first=sampleSubtitle->geometry();
  presentationModel.setScale(1.6);updateSample();const auto second=sampleSubtitle->geometry();
  if(first.topLeft()!=second.topLeft()||first.size()==second.size()||overlap()!=exact()){finish(false);return;}
  const auto checked=overlap();updateSample();
  if(overlap()!=checked){finish(false);return;}
  closeTopPopup();
  const bool ok=popupStack.size()==1&&popupStack.first()==lower&&!sampleSubtitle->isVisible()&&overlap().isEmpty();
  closeInline();finish(ok);
 }
 void compactStaticRetrySelftest(const QString& first){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"||
     QFileInfo(first).fileName()!="encoded-red.mkv"||QFileInfo(first).canonicalFilePath()!=first){QCoreApplication::exit(97);return;}
  ambient=false;open(first);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();auto* timer=new QTimer(this);
  connect(timer,&QTimer::timeout,this,[this,timer,elapsed,phase=0,surface=QPointer<Video>(),panel=QPointer<QWidget>(),stamp=qint64{},stable=qint64{},
      serial=quint64{},epoch=quint64{},uploads=quint64{},swaps=quint64{},history=quint64{},attempts=0u,permits=0u,decoded=QString(),seek=QString(),pts=QString(),sawFailure=false]()mutable{
   const auto now=elapsed->elapsed();
   auto finish=[&](bool ok,const char* reason){fprintf(stderr,"COMPACT_STATIC_RETRY %s phase=%d reason=%s\n",ok?"PASS":"FAIL",phase,reason);timer->stop();QCoreApplication::exit(ok?0:97);};
   if(now>30000||now-stamp>18000){finish(false,"timeout");return;}
   if(!video||!loadedSerial())return;if(phase&&(!surface||surface!=video)){finish(false,"renderer replaced");return;}
   auto same=[&]{return loadedSerial()==serial&&video->presentedEpoch()==epoch&&video->testEdgeUploads()==uploads&&video->actualSwaps()==swaps&&
       get("decoded-video-frames")==decoded&&get("seek-count")==seek&&get("time-pos")==pts&&get("pause")=="yes";};
   auto openPanel=[&](unsigned failures){
    attempts=video->testCompactProgramAttempts();history=video->effectHistoryUpdates();permits=video->testCompactStaticPermits();
    if(failures)video->testFailCompactProgramOnDemand(failures);
    auto* lower=new QWidget(videoHost);lower->setAttribute(Qt::WA_DeleteOnClose);auto* layout=new QVBoxLayout(lower);
    for(int i=0;i<6;++i)layout->addWidget(new QLabel(QString("Compact static test %1").arg(i)));
    panel=lower;placePopup(lower,controlAnchor(nullptr));
   };
   if(phase==0){if(video->actualSwaps()<10)return;surface=video;ambient=false;video->setAmbient(false);controlModel.hover(false);hideTimer.stop();closeInline();clearOsd();bar->hide();positionBar();cmd("set","pause","yes");phase=1;stamp=now;return;}
   if(phase==1||phase==6){if(get("pause")!="yes"||!video->presentationDemand())return;if(!same()){
      serial=loadedSerial();epoch=video->presentedEpoch();uploads=video->testEdgeUploads();swaps=video->actualSwaps();decoded=get("decoded-video-frames");seek=get("seek-count");pts=get("time-pos");stable=now;return;}
    if(now-stable<400||video->testCompactDemanded()||video->compactEffectBytes())return;
    const auto previous=phase;openPanel(previous==1?1:0);
    fprintf(stderr,"COMPACT_STATIC_BEFORE serial=%llu epoch=%llu uploads=%llu swaps=%llu decoded=%s seek=%s time=%s history=%llu\n",
        (unsigned long long)serial,(unsigned long long)epoch,(unsigned long long)uploads,(unsigned long long)swaps,qPrintable(decoded),qPrintable(seek),qPrintable(pts),(unsigned long long)history);
    phase=previous==1?2:7;stamp=now;return;}
   if(phase==5){
    if(video->presentationDemand()||video->testCompactStaticPermits()!=permits||video->compactEffectBytes()){finish(false,"stale callback or hidden blur work");return;}
    if(now-stamp<400)return;puts("COMPACT_STATIC_STALE_CROP_CLOSE_HIDE_DENIED");show();phase=6;stamp=now;stable=now;return;
   }
   if(!same()){finish(false,"static media counters changed");return;}
   if(phase==3||phase==8){
    if(video->testCompactDemanded()||video->compactEffectBytes()||!popupStack.isEmpty())return;
    const auto previous=phase;openPanel(previous==3?1:2);phase=previous==3?4:9;stamp=now;return;
   }
   if(!panel||!panel->isVisible()||popupStack.size()!=1||panel->graphicsEffect()||!video->testCompactDemanded()){finish(false,"popup ownership changed");return;}
   const auto tries=video->testCompactProgramAttempts();const auto failures=video->testCompactFailures();const auto bytes=video->compactEffectBytes();const auto updates=video->effectHistoryUpdates();
   if(failures==1&&tries==attempts+1&&!video->testCompactReady()&&!bytes&&updates==history&&!sawFailure){sawFailure=true;fprintf(stderr,"COMPACT_STATIC_FAILURE same=1 ready=0 attempts=%u bytes=0 history=%llu\n",tries,(unsigned long long)history);}
   if(phase==2&&tries==attempts+2&&!failures&&video->testCompactReady()&&bytes&&bytes<=72000&&updates==history+1){
    if(video->testCompactStaticPermits()!=permits+1){finish(false,"static permit count");return;}
    fprintf(stderr,"COMPACT_STATIC_RECOVERED same=1 attempts=%u bytes=%llu history=%llu\n",tries,(unsigned long long)bytes,(unsigned long long)updates);
    closeInline();phase=3;stamp=now;return;
   }
   if(phase==4&&failures==1&&tries==attempts+1&&!video->testCompactReady()&&!bytes&&updates==history){
    if(video->testCompactStaticPermits()!=permits){finish(false,"stale cancellation setup");return;}
    const auto original=panel->pos();panel->move(original+QPoint(96,0));if(panel->pos()==original){finish(false,"crop move not applied");return;}
    refreshPopupBlur();closeInline();hide();phase=5;stamp=now;return;
   }
   if(phase==7&&!failures&&video->testCompactReady()&&bytes&&bytes<=72000&&updates==history+1){
    if(video->testCompactStaticPermits()!=permits){finish(false,"new owner reused stale permission");return;}
    puts("COMPACT_STATIC_NEW_OWNER_READY_WITHOUT_RETRY");closeInline();phase=8;stamp=now;return;
   }
   if(phase==9&&failures==2&&tries==attempts+2&&!video->testCompactReady()&&!bytes&&updates==history){
    if(video->testCompactStaticPermits()!=permits+1){finish(false,"terminal retry count");return;}
    if(now-stamp<400)return;puts("COMPACT_STATIC_TERMINAL_TWO_FAILURES_NO_LOOP");closeInline();finish(true,"same paused popup, stale cancellation, terminal bounded retry");return;
   }
   if(now-stamp>=1500){fprintf(stderr,"COMPACT_STATIC_STUCK same=1 saw_failure=%d ready=%d failures=%u attempts=%u bytes=%llu history=%llu\n",sawFailure,video->testCompactReady(),failures,tries,(unsigned long long)bytes,(unsigned long long)updates);finish(false,"static popup blur did not recover");}
  });timer->start(10);
 }
 void blurSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"){QCoreApplication::exit(92);return;}
  changeVolume(5);open(file);auto check=new QTimer(this);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();
  connect(check,&QTimer::timeout,this,[this,check,elapsed,step=0,started=qint64{},raw=quint64{},frames=quint64{}]()mutable{
   auto finish=[&](bool ok){fprintf(stderr,"BLUR_SELFTEST %s step=%d history=%llu\n",ok?"PASS":"FAIL",step,static_cast<unsigned long long>(video?video->effectHistoryUpdates():0));check->stop();QCoreApplication::exit(ok?0:93);};
   if(elapsed->elapsed()>15000){fprintf(stderr,"blur test global timeout after %lldms at step %d\n",static_cast<long long>(elapsed->elapsed()),step);finish(false);return;}
   if(step==0){if(!canHideControls()||!video||video->presentedFrames()<20||elapsed->elapsed()<1800)return;
    // The one-shot artwork sample has already run; test invisible steady
    // playback rather than classify an explicit artwork request as blur.
    ambient=false;video->setAmbient(false);controlModel.hover(false);hideTimer.stop();bar->hide();positionBar();step=1;started=elapsed->elapsed();return;}
   if(step==1&&elapsed->elapsed()-started>200){raw=video->effectHistoryUpdates();frames=video->presentedFrames();step=2;started=elapsed->elapsed();return;}
   if(step==2&&elapsed->elapsed()-started>700){
    fprintf(stderr,"hidden history %llu -> %llu, frames %llu -> %llu\n",static_cast<unsigned long long>(raw),static_cast<unsigned long long>(video->effectHistoryUpdates()),static_cast<unsigned long long>(frames),static_cast<unsigned long long>(video->presentedFrames()));
    if(video->effectHistoryUpdates()!=raw||video->presentedFrames()<=frames+3){finish(false);return;}
    auto lower=new QWidget(videoHost);lower->setAttribute(Qt::WA_DeleteOnClose);auto layout=new QVBoxLayout(lower);for(int i=0;i<6;++i)layout->addWidget(new QLabel(QString("Underlying layer %1").arg(i)));
    placePopup(lower,controlAnchor(nullptr));auto upper=new QWidget(videoHost);upper->setAttribute(Qt::WA_DeleteOnClose);auto grid=new QVBoxLayout(upper);grid->addWidget(new QLabel("Upper popup"));grid->addWidget(new QPushButton("Apply"));placePopup(upper,controlAnchor(nullptr),true);
    if(popupStack.size()!=2||!lower->isVisible()||!upper->isVisible()||!lower->geometry().intersects(upper->geometry())){finish(false);return;}
    if(lower->graphicsEffect()||upper->graphicsEffect()||upper->property("myvidTintOverlap").value<QRegion>().isEmpty()){finish(false);return;}
    step=3;started=elapsed->elapsed();return;}
   if(step==3&&elapsed->elapsed()-started>250){
    if(!video->compactEffectBytes()){
     if(elapsed->elapsed()-started<8000)return;finish(false);return;}
    if(video->compactEffectBytes()>72000||popupStack.first()->graphicsEffect()){finish(false);return;}
    closeTopPopup();if(popupStack.size()!=1||popupStack.first()->graphicsEffect()){finish(false);return;}
    closeInline();step=4;started=elapsed->elapsed();return;}
   if(step==4&&elapsed->elapsed()-started>250){fprintf(stderr,"compact popup effects released=%d\n",video->compactEffectBytes()==0);finish(popupStack.isEmpty()&&video->compactEffectBytes()==0);}

  });check->start(25);
 }
 // Private real Wayland exposure regression. With EXTERNAL, the private
 // compositor harness drives workspace suspend/resume after each marker;
 // otherwise Qt's real hide/remap exercises the same application path.
 void exposureSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"||
     qEnvironmentVariable("PULSE_SINK")!="myvid_null"){QCoreApplication::exit(94);return;}
  const bool external=qEnvironmentVariableIsSet("MYVID_EXPOSURE_EXTERNAL");
  const bool unfocus=qEnvironmentVariableIsSet("MYVID_EXPOSURE_UNFOCUSED");
  const bool loss=qEnvironmentVariableIsSet("MYVID_EXPOSURE_LOSS_TEST");
  const auto only=qEnvironmentVariable("MYVID_EXPOSURE_VIDEO_ONLY");
  auto check=new QTimer(this);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();
  open(file);
  connect(check,&QTimer::timeout,this,[this,check,elapsed,external,unfocus,loss,only,focusChecked=false,step=0,started=qint64(0),frames=uint64_t(0),swaps=uint64_t(0),history=uint64_t(0),pcm=uint64_t(0),drops=uint64_t(0),seekCount=uint64_t(0),epoch=uint64_t(0),reclaims=0u,pos=0.,target=0.,still=QImage()]()mutable{
   const auto now=elapsed->elapsed();
   auto fail=[&](const char* why){fprintf(stderr,"EXPOSURE_SELFTEST FAIL step=%d %s\n",step,why);check->stop();QCoreApplication::exit(95);};
   auto marker=[&](const char* action){fprintf(stderr,"EXPOSURE_READY %s step=%d\n",action,step);fflush(stderr);};
   if(now>60000){fail("timeout");return;}
   if(step==0){
    if(!video||!visualExposed||video->actualSwaps()<10||get("played-audio-frames").toULongLong()<8000)return;
    if(external&&unfocus&&!focusChecked){swaps=video->actualSwaps();step=10;marker("unfocus");started=now;return;}
    queue();reclaims=video->hiddenVisualReclaims();step=1;marker("hide");if(!external)hide();return;
   }
   if(step==10){
    if(now-started>3000){fail("visible unfocused playback stopped");return;}
    if(!windowHandle()||windowHandle()->isActive())return;
    if(!visualExposed||!video->presentationDemand()){fail("unfocused incorrectly suspended");return;}
    if(video->actualSwaps()<swaps+3)return;
    focusChecked=true;step=0;return;
   }
   if(step==1){
    if(visualExposed||video->presentationDemand()||get("video-present-queue-limit")!="1")return;
    if((external||!video->hiddenReleaseDeferred())&&(video->hasHiddenRecreatableStorage()||video->hiddenVisualReclaims()<=reclaims||(video->hasVisualPlanes()&&!video->hiddenAuthoritativeStill()))){fail("app-owned visual resources retained");return;}
    if(timer.interval()!=250){fail("hidden UI cadence");return;}
    frames=video->presentedFrames();swaps=video->actualSwaps();history=video->effectHistoryUpdates();
    pos=get("time-pos").toDouble();pcm=get("played-audio-frames").toULongLong();drops=get("dropped-video-frames").toULongLong();
    started=now;step=2;return;
   }
   if(step==2){
    if(now-started<650)return;
    if(visualExposed||(!video->hiddenReleaseDeferred()&&video->hasVisualPlanes())||video->presentedFrames()!=frames||video->actualSwaps()!=swaps||video->effectHistoryUpdates()!=history){fail("hidden visual work");return;}
    if(get("time-pos").toDouble()<pos+.25||get("played-audio-frames").toULongLong()<=pcm+8000){if(now-started<1500)return;fail("hidden audio stalled");return;}
    if(get("dropped-video-frames").toULongLong()!=drops){fprintf(stderr,"hidden drops before=%llu after=%llu queue-limit=%s\n",static_cast<unsigned long long>(drops),static_cast<unsigned long long>(get("dropped-video-frames").toULongLong()),qPrintable(get("video-present-queue-limit")));fail("hidden fake drops");return;}
    if(!mediaBus||mediaBus->values("org.mpris.MediaPlayer2.Player").value("Position").toLongLong()<qlonglong((pos+.25)*1000000)){fail("hidden MPRIS position");return;}
    target=qMin(get("duration").toDouble()-2.,get("time-pos").toDouble()+1.2);
    if(!(target>0)){fail("fixture too short");return;}
    seekCount=get("seek-count").toULongLong();cmd("seek",QString::number(target,'f',6),"absolute+exact");step=3;started=now;return;
   }
   if(step==3){
    if(now-started>5000){fail("hidden seek timeout");return;}
    if(get("seek-count").toULongLong()<=seekCount||get("seek-outcome")!="presented"||seekView().requestedTicket)return;
    if(video->presentedFrames()!=frames||(!video->hiddenReleaseDeferred()&&video->hasVisualPlanes())){fail("hidden seek painted");return;}
    step=4;marker("show");if(!external)show();started=now;return;
   }
   if(step==4){
    if(now-started>3000){fail("reveal did not resume");return;}
    if(!visualExposed||!video->presentationDemand()||video->actualSwaps()<swaps+5)return;
    if(qAbs(video->presentedPts()-get("time-pos").toDouble())>.35){fail("reveal out of audio sync");return;}
    if(external&&!inlinePopup){fail("popup lost across suspension");return;}
    closeInline();cmd("set","pause","yes");step=5;started=now;return;
   }
   if(step==5){
    if(get("pause")!="yes"||get("ui-dormant")!="yes"||now-started<250)return;
    still=video->grabFramebuffer();if(still.isNull()){fail("no paused still");return;}
    frames=video->presentedFrames();epoch=video->presentedEpoch();seekCount=get("seek-count").toULongLong();
    reclaims=video->hiddenVisualReclaims();step=6;marker("hide");if(!external)hide();return;
   }
   if(step==6){
    if(visualExposed)return;
    if((external||!video->hiddenReleaseDeferred())&&(video->hasHiddenRecreatableStorage()||video->hiddenVisualReclaims()<=reclaims||(video->hasVisualPlanes()&&!video->hiddenAuthoritativeStill()))){fail("paused recreatable visuals retained");return;}
    step=7;marker("show");if(!external)show();started=now;return;
   }
   if(step==7){
    if(now-started>3000){fail("paused restore timeout");return;}
    if(!visualExposed||!video->hasVisualPlanes()||now-started<200)return;
    if(video->presentedFrames()!=frames||video->presentedEpoch()!=epoch||get("seek-count").toULongLong()!=seekCount||get("pause")!="yes"){fail("paused fake frame/seek");return;}
    const auto restored=video->grabFramebuffer();if(restored.size()!=still.size()){fail("paused framebuffer size");return;}
    int changed=0;for(int y=2;y<8;++y)for(int x=2;x<8;++x){
     const int px=still.width()*x/10,py=still.height()*y/10;
     const auto a=still.pixelColor(px,py),b=restored.pixelColor(px,py);
     if(qMax(qAbs(a.red()-b.red()),qMax(qAbs(a.green()-b.green()),qAbs(a.blue()-b.blue())))>2)++changed;
    }
    if(changed>1){fail("paused exact pixels");return;}
    if(only.isEmpty()){
     fprintf(stderr,"EXPOSURE_SELFTEST PASS hidden reclaims=%u paused changed=%d frame=%llu\n",video->hiddenVisualReclaims(),changed,static_cast<unsigned long long>(frames));
     check->stop();QCoreApplication::exit(0);return;
    }
    fprintf(stderr,"EXPOSURE paused exact changed=%d\n",changed);
    if(loss){
     step=17;marker("hide");if(!external)hide();started=now;return;
    }
    cmd("set","pause","no");step=14;marker("hide");if(!external)hide();started=now;return;
   }
   if(step==17){
    if(now-started>3000){fail("hidden loss setup");return;}
    if(visualExposed)return;
    if(!video->testDropAuthoritativeStill()||video->hasVisualPlanes()){fail("simulated loss did not remove sole still");return;}
    step=18;marker("show");if(!external)show();started=now;return;
   }
   if(step==18){
    if(now-started>5000){fail("lost context exact recovery timeout");return;}
    if(!visualExposed||!video->hasVisualPlanes()||seekView().requestedTicket||video->presentedEpoch()==epoch)return;
    if(get("pause")!="yes"||get("seek-count").toULongLong()!=seekCount+1){fail("lost context recovery altered pause/seek count");return;}
    const auto recovered=video->grabFramebuffer();if(recovered.size()!=still.size()){fail("lost context framebuffer size");return;}
    int changed=0;for(int y=2;y<8;++y)for(int x=2;x<8;++x){
     const int px=still.width()*x/10,py=still.height()*y/10;
     const auto a=still.pixelColor(px,py),b=recovered.pixelColor(px,py);
     if(qMax(qAbs(a.red()-b.red()),qMax(qAbs(a.green()-b.green()),qAbs(a.blue()-b.blue())))>2)++changed;
    }
    if(changed>1){fail("lost context exact pixels");return;}
    fprintf(stderr,"EXPOSURE deliberate sole-still loss recovered exactly changed=%d\n",changed);
    cmd("set","pause","no");step=14;marker("hide");if(!external)hide();started=now;return;
   }
   if(step==14){
    if(now-started>3000){fail("hidden EOF setup");return;}
    if(visualExposed||get("pause")!="no"||get("video-present-queue-limit")!="1")return;
    frames=video->presentedFrames();swaps=video->actualSwaps();drops=get("dropped-video-frames").toULongLong();
    target=get("duration").toDouble()-.8;
    if(!(target>1)){fail("hidden EOF fixture");return;}
    cmd("seek",QString::number(target,'f',6),"absolute+exact");step=15;started=now;return;
   }
   if(step==15){
    if(now-started>6000){fail("hidden EOF timeout");return;}
    if(get("seek-outcome")!="presented"||seekView().requestedTicket||get("playback-eof")!="yes")return;
    if(video->presentedFrames()!=frames||video->actualSwaps()!=swaps||
       get("dropped-video-frames").toULongLong()!=drops){fail("hidden EOF fake visual/drop");return;}
    seekCount=get("seek-count").toULongLong();step=16;marker("show");if(!external)show();started=now;return;
   }
   if(step==16){
    if(now-started>3000){fail("hidden EOF restore timeout");return;}
    if(!visualExposed||!video->hasVisualPlanes()||video->actualSwaps()<=swaps)return;
    if(video->presentedPts()<get("duration").toDouble()-.25||
       get("playback-eof")!="yes"||get("seek-count").toULongLong()!=seekCount){fail("hidden EOF final frame/seek");return;}
    fprintf(stderr,"EXPOSURE hidden EOF final PTS=%.3f; opening video-only\n",video->presentedPts());
    swaps=video->actualSwaps();open(only);step=8;started=now;return;
   }
   if(step==8){
    if(now-started>5000){fail("video-only open timeout");return;}
    if(get("path")!=only||get("pause")!="no"||video->actualSwaps()<swaps+5)return;
    step=9;marker("hide");if(!external)hide();return;
   }
   if(step==9){
    if(visualExposed||get("video-hidden-hold")!="yes"||get("ui-dormant")!="yes")return;
    if(get("pause")!="no"||timer.isActive()){fail("video-only hold not dormant/changed explicit pause");return;}
    pos=take(my_prop(p,"time-pos")).toDouble();frames=take(my_prop(p,"decoded-video-frames")).toULongLong();started=now;step=11;return;
   }
   if(step==11){
    if(now-started<500)return;
    if(qAbs(take(my_prop(p,"time-pos")).toDouble()-pos)>.001||take(my_prop(p,"decoded-video-frames")).toULongLong()!=frames){fail("video-only hold advanced");return;}
    cmd("seek","2.25","absolute+exact");step=12;started=now;return;
   }
   if(step==12){
    if(now-started>5000){fail("video-only hidden seek timeout");return;}
    if(get("seek-outcome")!="presented"||seekView().requestedTicket||get("video-hidden-hold")!="yes")return;
    if(qAbs(get("time-pos").toDouble()-2.25)>.05||get("pause")!="no"||(!video->hiddenReleaseDeferred()&&video->hasVisualPlanes())){fail("video-only hidden exact position/resources");return;}
    swaps=video->actualSwaps();step=13;marker("show");if(!external)show();started=now;return;
   }
   if(step==13){
    if(now-started>3500){fail("video-only reveal timeout");return;}
    if(!visualExposed||get("video-hidden-hold")!="no"||video->actualSwaps()<swaps+5||get("time-pos").toDouble()<2.5)return;
    if(get("pause")!="no"){fail("video-only reveal changed pause");return;}
    fprintf(stderr,"EXPOSURE_SELFTEST PASS hidden reclaims=%u video-only hold/seek/resume exact\n",video->hiddenVisualReclaims());
    check->stop();QCoreApplication::exit(0);
   }
  });check->start(25);
 }
 void archiveDispatchSelftest(const QString& source){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"){QCoreApplication::exit(96);return;}
  changeVolume(0);
  QMimeData mime;
  if(source.startsWith("http://")){
   mime.setText(source);
   QScopedValueRollback<const QMimeData*> data(selftestClipboard,&mime);
   QKeyEvent paste(QEvent::KeyPress,Qt::Key_V,Qt::ControlModifier);
   QApplication::sendEvent(videoHost,&paste);
  }else{
   mime.setUrls({QUrl::fromLocalFile(source)});
   QDragEnterEvent enter(QPoint(10,10),Qt::CopyAction,&mime,Qt::LeftButton,Qt::NoModifier);
   QApplication::sendEvent(this,&enter);
   QDropEvent drop(QPointF(10,10),Qt::CopyAction,&mime,Qt::LeftButton,Qt::NoModifier);
   QApplication::sendEvent(this,&drop);
   if(!enter.isAccepted()||!drop.isAccepted()){QCoreApplication::exit(96);return;}
  }
  auto check=new QTimer(this);auto clock=std::make_shared<QElapsedTimer>();clock->start();
  connect(check,&QTimer::timeout,this,[this,check,clock,first=quint64(0)]() mutable{
   auto finish=[&](bool ok){fprintf(stderr,"ARCHIVE_DISPATCH %s list=%s pos=%s time=%s status=%s\n",ok?"PASS":"FAIL",qPrintable(get("playlist-count")),qPrintable(get("playlist-pos")),qPrintable(get("time-pos")),qPrintable(get("status")));check->stop();QCoreApplication::exit(ok?0:96);};
   if(clock->elapsed()>10000){finish(false);return;}
   if(playlistSnapshot.size()>2){finish(false);return;}
   if(playlistSnapshot.size()!=2||get("playlist-count")!="2"||!video||get("video-params/w")!="64"||get("time-pos").toDouble()<.2||video->presentedFrames()<2)return;
   if(playlistSnapshot[0].toObject()["title"]!="first.mkv"||playlistSnapshot[1].toObject()["title"]!="second.mkv"){finish(false);return;}
   if(!first&&get("playlist-pos")=="0"){
    first=loadedSerial();cmd("playlist-play-index","1");return;
   }
   if(first&&loadedSerial()!=first&&get("playlist-pos")=="1"){finish(true);return;}
  });check->start(25);
 }
 void ambientHiddenQueueSelftest(const QString& first,bool mixed=false){
  const auto root=qEnvironmentVariable("MYVID_HIDDEN_QUEUE_ROOT");
  const auto second=qEnvironmentVariable("MYVID_HIDDEN_QUEUE_EXTERNAL");
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("MYVID_PRIVATE_HIDDEN_QUEUE")!="1"||
     qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"||!qEnvironmentVariableIsSet("WAYLAND_DISPLAY")||
     QFileInfo::exists("/home/a")||root!="/fixture/work/media"||
     first!=QDir(root).filePath(mixed?"mixed-red.mkv":"encoded-red.mkv")||second!=QDir(root).filePath(mixed?"mixed-blue.nut":"external-blue.mkv")||
     !QFileInfo(first).isFile()||!QFileInfo(second).isFile()){QCoreApplication::exit(98);return;}
  ambient=true;resize(640,360);showFullScreen();
  if(!openSources({first})){QCoreApplication::exit(98);return;}
  auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();
  auto actualQtSwaps=std::make_shared<quint64>(0);
  auto check=new QTimer(this);
  connect(check,&QTimer::timeout,this,[this,check,elapsed,actualQtSwaps,first,second,mixed,step=0,surface=QPointer<Video>(),
      before=Video::TestEdgeProbe{},stamp=qint64(0),stable=qint64(0),lastProbe=qint64(-250),
      uploads=quint64{},frames=quint64{},swaps=quint64{},hiddenQt=quint64{},revealQt=quint64{},
      epoch=quint64{},serial=quint64{},seeks=quint64{},edgeUpload=quint64{},history=quint64{},
      texture=GLuint{},reclaims=0u,secondStarted=false,lateSerialPending=false,lateSerialQt=quint64{},resumeQt=quint64{},queueProbe=Video::TestEdgeProbe{}]()mutable{
   const auto now=elapsed->elapsed();
   auto finish=[&](bool ok,const char* reason){
    fprintf(stderr,"AMBIENT_HIDDEN_QUEUE %s step=%d reason=%s elapsed=%lld\n",ok?"PASS":"FAIL",step,reason,static_cast<long long>(now));
    if(!ok&&step==5&&video){
     fprintf(stderr,"AMBIENT_HIDDEN_QUEUE_SWITCH_STATE serial=%llu/%llu epoch=%llu/%llu swaps=%llu/%llu path_match=%d row=%s pause=%s video=%sx%s edge_ready=%d held=%d probe_geometry=%d read=%d state=%d margin=%.3f rgb=%d,%d,%d depth=%d,%d confidence=%d,%d status=%s\n",
        static_cast<unsigned long long>(loadedSerial()),static_cast<unsigned long long>(serial),
        static_cast<unsigned long long>(video->presentedEpoch()),static_cast<unsigned long long>(epoch),
        static_cast<unsigned long long>(video->actualSwaps()),static_cast<unsigned long long>(swaps),
        get("path")==second,qPrintable(get("playlist-pos")),qPrintable(get("pause")),qPrintable(get("video-params/w")),qPrintable(get("video-params/h")),
        video->testEdgeReady(),video->testHeldEncodedProof(),queueProbe.geometry,queueProbe.read,queueProbe.state,queueProbe.margin,
        queueProbe.red,queueProbe.green,queueProbe.blue,queueProbe.depth[0],queueProbe.depth[1],queueProbe.confidence[0],queueProbe.confidence[1],qPrintable(get("status")));
    }
    check->stop();QCoreApplication::exit(ok?0:98);
   };
   auto advance=[&](int next){step=next;stamp=now;lastProbe=-250;};
   auto ready=[&](const char* action){fprintf(stderr,"AMBIENT_HIDDEN_QUEUE_READY %s\n",action);fflush(stderr);};
   auto mem=[&](const char* key){return video->memoryMetrics().value(QString::fromLatin1(key)).toULongLong();};
   auto stableFrame=[&]{return video->testEdgeUploads()==uploads&&video->presentedFrames()==frames&&video->actualSwaps()==swaps;};
   auto sameMedia=[&]{return loadedSerial()==serial&&get("path")==first&&get("pause")=="yes"&&
       video->presentedEpoch()==epoch&&get("seek-count").toULongLong()==seeks&&stableFrame();};
   auto sample=[&](bool external,Video::TestEdgeProbe& out){
    if(now-lastProbe<250)return false;lastProbe=now;out=video->testEdgeProbe(external,false,mixed);
    return out.geometry&&out.read&&out.state&&(!mixed||out.outerRead);
   };
   auto red=[&](const Video::TestEdgeProbe& p){return p.glow&&p.red>p.green+12&&p.red>p.blue+12&&
       (!mixed||(p.outerRead&&p.outerRed>p.outerGreen+12&&p.outerRed>p.outerBlue+12));};
   auto blue=[&](const Video::TestEdgeProbe& p){return p.glow&&p.blue>p.red+12&&p.blue>p.green+12&&
       (!mixed||(p.outerRead&&p.outerBlue>p.outerRed+12&&p.outerBlue>p.outerGreen+12));};
   auto proof=[&](const Video::TestEdgeProbe& p,int depth){
    return p.confidence[0]==24&&p.depth[0]>0&&p.confidence[1]==0&&p.depth[1]==0&&
        (!mixed||(qAbs(p.depth[0]-depth)<=1&&p.descriptorDepth[0]==p.depth[0]&&p.descriptorConfidence[0]>=23&&
          p.descriptorDepth[1]==0&&p.descriptorConfidence[1]==0));
   };
   auto selectQueue=[&]{
    // A lazy row must activate the exact real cached click token.
    if(playlistSnapshot.size()!=2){finish(false,"queued snapshot missing");return;}
    const auto row=playlistSnapshot[1].toObject();
    const auto token=row.value("filename").toString();
    const auto prefix=QStringLiteral("myvid-pending:");
    bool tokenOk=false;
    const auto rowId=token.startsWith(prefix)?token.mid(prefix.size()).toULongLong(&tokenOk):0;
    if(row.value("title").toString()!=second||!tokenOk||!rowId||token!=prefix+QString::number(rowId)||row.value("provisional").toBool()){
     finish(false,"queued source/token mismatch");return;
    }
    fprintf(stderr,"AMBIENT_HIDDEN_QUEUE_SWITCH_SELECT row=1 pending_token=%s source_match=1\n",qPrintable(token));
    cmd("playlist-play-index","1",token);advance(5);
   };
   auto resumeCurrent=[&]{
    // Resume the actual decoder on the same queued source. The first
    // subsequent presentation must carry the held detector proof, not
    // silently wait through another 24-frame certification interval.
    resumeQt=*actualQtSwaps;cmd("set","pause","no");advance(7);
   };
   if(now>60000||now-stamp>18000){finish(false,"timeout");return;}
   if(!video||!loadedSerial())return;
   if(step>0&&(!surface||video!=surface)){finish(false,"renderer recreated");return;}
   if(step==0){
    if(!visualExposed||get("path")!=first||video->presentedFrames()<24||video->actualSwaps()<24||video->testEdgeUploads()<24)return;
    Video::TestEdgeProbe probe;
    if(!sample(false,probe)||!red(probe)||!proof(probe,20))return;
    if(!video->testEdgeReady()||mem("embedded_detection_nominal_bytes")!=2624||video->testHeldEncodedProof()||
       (mixed&&(mem("frame_raster_width")!=320||mem("frame_raster_height")!=128||mem("frame_layout")!=0))){finish(false,"ordinary two-strip evidence");return;}
    surface=video;
    connect(video,&QOpenGLWidget::frameSwapped,this,[actualQtSwaps]{++*actualQtSwaps;});
    if(!enqueueSources({second})){finish(false,"queue admission");return;}
    cmd("set","pause","yes");advance(1);return;
   }
   if(step==1){
    if(lateSerialPending){
     // Require a real Qt swap after the production observer's coalesced
     // repaint, while the decoder-frame/epoch/upload receipts stay still.
     if(!sameMedia()||!video->testEdgeReady()||video->testEdgeTexture()!=texture||
        video->testEdgeStateUpload()!=edgeUpload||video->effectHistoryUpdates()!=history||
        mem("embedded_detection_nominal_bytes")!=2624||video->testHeldEncodedProof()){
      finish(false,"late serial erased current encoded proof");return;
     }
     if(*actualQtSwaps<=lateSerialQt)return;
     Video::TestEdgeProbe probe;if(!sample(false,probe))return;
     const bool exact=red(probe)&&proof(probe,20)&&probe.width==before.width&&probe.height==before.height&&
        probe.x==before.x&&probe.y==before.y&&qAbs(probe.margin-before.margin)<.001&&
        probe.depth[0]==before.depth[0]&&probe.depth[1]==before.depth[1]&&
        probe.confidence[0]==before.confidence[0]&&probe.confidence[1]==before.confidence[1]&&
        qMax(qAbs(probe.red-before.red),qMax(qAbs(probe.green-before.green),qAbs(probe.blue-before.blue)))<=2&&
        (!mixed||qMax(qAbs(probe.outerRed-before.outerRed),
           qMax(qAbs(probe.outerGreen-before.outerGreen),qAbs(probe.outerBlue-before.outerBlue)))<=2);
     if(!exact){finish(false,"late serial changed pixels or proof");return;}
     fprintf(stderr,"AMBIENT_HIDDEN_QUEUE_LATE_SERIAL_PROOF_PASS epoch=%llu uploads=%llu texture=%u confidence=%d qt_swaps=%llu bytes=2624\n",
        static_cast<unsigned long long>(epoch),static_cast<unsigned long long>(uploads),texture,probe.confidence[0],
        static_cast<unsigned long long>(*actualQtSwaps-lateSerialQt));
     advance(2);ready("hide");return;
    }
    if(get("playlist-count")!="2"||get("pause")!="yes"||get("ui-dormant")!="yes"||seekView().requestedTicket||video->seekingFrame()||!video->testHoldableEncodedStill())return;
    if(!stableFrame()){uploads=video->testEdgeUploads();frames=video->presentedFrames();swaps=video->actualSwaps();stable=now;return;}
    if(now-stable<250)return;
    Video::TestEdgeProbe probe;
    if(!sample(false,probe)||!red(probe)||!proof(probe,20))return;
    if(mem("embedded_detection_nominal_bytes")!=2624||!video->testEdgeTexture()||video->testHeldEncodedProof()||
       video->testEdgeStateUpload()!=uploads){finish(false,"authoritative paused setup");return;}
    before=probe;epoch=video->presentedEpoch();serial=loadedSerial();seeks=get("seek-count").toULongLong();
    edgeUpload=video->testEdgeStateUpload();texture=video->testEdgeTexture();history=video->effectHistoryUpdates();reclaims=video->hiddenVisualReclaims();
    fprintf(stderr,"AMBIENT_HIDDEN_QUEUE_SOURCE epoch=%llu serial=%llu uploads=%llu frames=%llu swaps=%llu edge=%u depth=%d confidence=%d target=%dx%d rgb=%d,%d,%d\n",
        static_cast<unsigned long long>(epoch),static_cast<unsigned long long>(serial),static_cast<unsigned long long>(uploads),
        static_cast<unsigned long long>(frames),static_cast<unsigned long long>(swaps),texture,before.depth[0],before.confidence[0],before.width,before.height,before.red,before.green,before.blue);
    // Model delayed UI serial observation after the actual paused native
    // frame already earned its votes. This calls the same production
    // resetAmbient() as tick(), not a test-only bypass or a decoder seek.
    lateSerialPending=true;lateSerialQt=*actualQtSwaps;
    video->resetAmbient();return;
   }
   if(step==2){
    if(visualExposed||video->presentationDemand()||video->hiddenReleaseDeferred())return;
    if(!sameMedia()||!video->hiddenAuthoritativeStill()||!video->testHeldEncodedProof()||!video->testOnlyHeldEncodedProof()||
       video->hiddenVisualReclaims()<=reclaims||video->hasHiddenRecreatableStorage()||
       mem("embedded_detection_nominal_bytes")!=1312||mem("total_effect_nominal_bytes")!=1312||
       mem("history_nominal_bytes")||mem("prefilter_nominal_bytes")||mem("subtitle_nominal_bytes")||
       !mem("current_frame_valid")||video->testEdgeTexture()!=texture||video->testEdgeStateUpload()!=edgeUpload){
      finish(false,"hidden exact one strip");return;
    }
    if(video->effectHistoryUpdates()!=history){finish(false,"hidden effect work");return;}
    hiddenQt=*actualQtSwaps;advance(3);return;
   }
   if(step==3){
    if(now-stamp<500)return;
    if(visualExposed||video->presentationDemand()||!sameMedia()||*actualQtSwaps!=hiddenQt||
       !video->testHeldEncodedProof()||!video->testOnlyHeldEncodedProof()||video->testEdgeTexture()!=texture||video->testEdgeStateUpload()!=edgeUpload||
       mem("embedded_detection_nominal_bytes")!=1312||mem("total_effect_nominal_bytes")!=1312||
       video->effectHistoryUpdates()!=history){finish(false,"hidden work or evidence changed");return;}
    fprintf(stderr,"AMBIENT_HIDDEN_QUEUE_HIDDEN_PASS bytes=1312 texture=%u uploads=%llu\n",texture,static_cast<unsigned long long>(uploads));
    revealQt=*actualQtSwaps;advance(4);ready("show");return;
   }
   if(step==4){
    if(!visualExposed||!video->presentationDemand()||*actualQtSwaps<=revealQt)return;
    if(!sameMedia()||!video->testHeldEncodedProof()||!video->testOnlyHeldEncodedProof()||video->testEdgeTexture()!=texture||
       video->testEdgeStateUpload()!=edgeUpload||mem("embedded_detection_nominal_bytes")!=1312){
      finish(false,"reveal lost exact still or voted again");return;
    }
    Video::TestEdgeProbe probe;if(!sample(false,probe))return;
    const bool exact=red(probe)&&probe.width==before.width&&probe.height==before.height&&probe.x==before.x&&probe.y==before.y&&
       qAbs(probe.margin-before.margin)<.001&&probe.depth[0]==before.depth[0]&&probe.depth[1]==before.depth[1]&&
       probe.confidence[0]==before.confidence[0]&&probe.confidence[1]==before.confidence[1]&&
       qMax(qAbs(probe.red-before.red),qMax(qAbs(probe.green-before.green),qAbs(probe.blue-before.blue)))<=2&&
       (!mixed||(proof(probe,20)&&qMax(qAbs(probe.outerRed-before.outerRed),
          qMax(qAbs(probe.outerGreen-before.outerGreen),qAbs(probe.outerBlue-before.outerBlue)))<=2));
    if(!exact){finish(false,"reveal pixel/geometry/evidence changed");return;}
    fprintf(stderr,"AMBIENT_HIDDEN_QUEUE_REVEAL_PASS texture=%u bytes=1312 uploads=%llu qt_swaps=%llu rgb=%d,%d,%d\n",
       texture,static_cast<unsigned long long>(uploads),static_cast<unsigned long long>(*actualQtSwaps-revealQt),probe.red,probe.green,probe.blue);
    if(mixed){revealQt=*actualQtSwaps;advance(6);ready("resize");return;}
    resumeCurrent();return;
   }
   if(step==6){
    // The external private compositor delivers the actual changed geometry.
    // No resize, seek, paint, frame or fake owner is injected by this probe.
    if(!visualExposed||!video->presentationDemand()||*actualQtSwaps<=revealQt)return;
    if(!sameMedia()){finish(false,"resize changed authoritative source");return;}
    Video::TestEdgeProbe probe;if(!sample(false,probe)||probe.width!=480||probe.height!=320)return;
    if(!red(probe)||!proof(probe,20)||probe.depth[0]!=before.depth[0]||probe.confidence[0]!=before.confidence[0]||
       (probe.width==before.width&&probe.height==before.height)||qAbs(probe.margin-before.margin)<1.||
       !video->testHeldEncodedProof()||!video->testOnlyHeldEncodedProof()||video->testEdgeStateUpload()!=edgeUpload||
       mem("embedded_detection_nominal_bytes")!=1312||mem("total_effect_nominal_bytes")<1312){
      finish(false,"mixed reproject owner/evidence/pixel/geometry");return;
    }
    fprintf(stderr,"AMBIENT_MIXED_REPROJECT_PASS epoch=%llu uploads=%llu old_target=%dx%d target=%dx%d depth=%d confidence=%d bytes=1312 inside=%d,%d,%d exterior=%d,%d,%d\n",
       static_cast<unsigned long long>(epoch),static_cast<unsigned long long>(uploads),before.width,before.height,probe.width,probe.height,probe.depth[0],probe.confidence[0],
       probe.red,probe.green,probe.blue,probe.outerRed,probe.outerGreen,probe.outerBlue);
    resumeCurrent();return;
   }
   if(step==7){
    if(!visualExposed||!video->presentationDemand()||loadedSerial()!=serial||get("path")!=first||
       video->presentedEpoch()!=epoch||get("seek-count").toULongLong()!=seeks||video->seekingFrame()){
      finish(false,"resume changed source/epoch/seek/visibility");return;
    }
    const auto currentUploads=video->testEdgeUploads();
    if(currentUploads<uploads||currentUploads-uploads>=24){finish(false,"resume missed first detector window");return;}
    if(get("pause")!="no"||currentUploads==uploads||video->presentedFrames()<=frames||video->actualSwaps()<=swaps||*actualQtSwaps<=resumeQt)return;
    Video::TestEdgeProbe probe;if(!sample(false,probe))return;
    if(!red(probe)||!proof(probe,20)||probe.depth[0]!=before.depth[0]||
       !video->testEdgeReady()||video->testHeldEncodedProof()||video->testEdgeStateUpload()!=currentUploads||
       mem("embedded_detection_nominal_bytes")!=2624){
      finish(false,"same-stream first resume lost detector proof");return;
    }
    fprintf(stderr,"AMBIENT_HIDDEN_QUEUE_RESUME_PROOF_PASS epoch=%llu uploads_delta=%llu qt_swaps=%llu confidence=%d bytes=2624 rgb=%d,%d,%d\n",
       static_cast<unsigned long long>(epoch),static_cast<unsigned long long>(currentUploads-uploads),
       static_cast<unsigned long long>(*actualQtSwaps-resumeQt),probe.confidence[0],probe.red,probe.green,probe.blue);
    uploads=currentUploads;frames=video->presentedFrames();swaps=video->actualSwaps();
    selectQueue();return;
   }
   if(step==5){
    if(loadedSerial()==serial||video->presentedEpoch()==epoch||video->actualSwaps()<=swaps||get("path")!=second||get("playlist-pos")!="1")return;
    if(video->testHeldEncodedProof()){finish(false,"old encoded proof survived new source");return;}
    if(mixed&&!secondStarted){secondStarted=true;if(get("pause")=="yes")cmd("set","pause","no");return;}
    if(mixed&&video->testEdgeUploads()<uploads+24)return;
    // Observe the existing bounded sample only; no added GL readback.
    if(!sample(true,queueProbe)||!blue(queueProbe)||(mixed&&!proof(queueProbe,24)))return;
    const auto& probe=queueProbe;
    if(probe.margin<4.||(mixed?!proof(probe,24):(probe.depth[0]!=0||probe.depth[1]!=0||probe.confidence[0]!=0||probe.confidence[1]!=0))||
       !video->testEdgeReady()||video->testEdgeStateUpload()!=video->testEdgeUploads()||mem("embedded_detection_nominal_bytes")!=2624||
       mem("frame_raster_width")!=320||mem("frame_raster_height")!=(mixed?144:128)||(mixed&&mem("frame_layout")!=1)||
       probe.red>=probe.blue||get("playlist-count")!="2"){
      finish(false,"new external geometry or stale classification");return;
    }
    fprintf(stderr,"AMBIENT_HIDDEN_QUEUE_SWITCH_PASS serial=%llu epoch=%llu margin=%.3f rgb=%d,%d,%d\n",
       static_cast<unsigned long long>(loadedSerial()),static_cast<unsigned long long>(video->presentedEpoch()),probe.margin,probe.red,probe.green,probe.blue);
    if(mixed)fprintf(stderr,"AMBIENT_MIXED_QUEUE_PASS serial=%llu epoch=%llu uploads=%llu depth=%d confidence=%d layout=NV12 raster=320x144 inside=%d,%d,%d exterior=%d,%d,%d\n",
       static_cast<unsigned long long>(loadedSerial()),static_cast<unsigned long long>(video->presentedEpoch()),
       static_cast<unsigned long long>(video->testEdgeUploads()),probe.depth[0],probe.confidence[0],probe.red,probe.green,probe.blue,probe.outerRed,probe.outerGreen,probe.outerBlue);
    finish(true,mixed?"same renderer, mixed paused reproject, mixed blue queue":"same renderer, exact paused proof, external blue queue");return;
   }
  });check->start(25);
 }
 void authoredViewportSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"||
     qEnvironmentVariable("MYVID_ASS_VIEWPORT_TEST")!="1"||QFileInfo(file).fileName()!="authored-viewport.mkv"){
   QCoreApplication::exit(99);return;
  }
  // The isolated harness supplies independent libass crop dimensions for
  // this font installation: small hinted glyphs are not area-linear.
  auto oracle=[](const char* key){
   const auto parts=qEnvironmentVariable(key).split('x');bool w=false,h=false;
   if(parts.size()!=2)return QSize();
   const auto width=parts[0].toInt(&w),height=parts[1].toInt(&h);
   return w&&h&&width>0&&height>0?QSize(width,height):QSize();
  };
  const auto expectedSmall=oracle("MYVID_ASS_VIEWPORT_EXPECT_SMALL"),expectedLarge=oracle("MYVID_ASS_VIEWPORT_EXPECT_LARGE");
  if(expectedSmall.isEmpty()||expectedLarge.width()<=expectedSmall.width()||expectedLarge.height()<expectedSmall.height()){
   QCoreApplication::exit(99);return;
  }
  open(file);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();auto* check=new QTimer(this);
  connect(check,&QTimer::timeout,this,[this,check,elapsed,expectedSmall,expectedLarge,step=0,stable=qint64{},serial=quint64{},
      uploads=uint64_t{},epoch=uint64_t{},swaps=uint64_t{},decoded=uint64_t{},seeks=uint64_t{},plane=GLuint{},
      pos=0.,small=Video::TestSubtitleViewportProbe{},large=Video::TestSubtitleViewportProbe{}]()mutable{
   const auto now=elapsed->elapsed();
   const auto cue=video?video->testSubtitleViewportProbe():Video::TestSubtitleViewportProbe{};
   auto finish=[&](bool ok,const char* reason){
    fprintf(stderr,"ASS_NATIVE_VIEWPORT %s step=%d reason=%s target=%dx%d crop=%dx%d id=%llu bytes=%llu small=%llu larger=%llu uploads=%llu decoded=%llu seeks=%llu exact=%d\n",
      ok?"PASS":"FAIL",step,reason,cue.target.width(),cue.target.height(),cue.crop.width(),cue.crop.height(),
      static_cast<unsigned long long>(cue.id),static_cast<unsigned long long>(cue.bytes),
      static_cast<unsigned long long>(small.bytes),static_cast<unsigned long long>(large.bytes),
      static_cast<unsigned long long>(video?video->testEdgeUploads():0),
      static_cast<unsigned long long>(get("decoded-video-frames").toULongLong()),
      static_cast<unsigned long long>(get("seek-count").toULongLong()),cue.exact);
    check->stop();QCoreApplication::exit(ok?0:99);
   };
   if(now>25000){finish(false,"timeout");return;}
   if(!video||!loadedSerial())return;
   if(serial&&loadedSerial()!=serial){finish(false,"row changed");return;}
   auto centered=[&](const Video::TestSubtitleViewportProbe& a){
    return qAbs(a.rect.x()+a.rect.z()/2-.5)<.03&&qAbs(a.rect.y()+a.rect.w()/2-.5)<.06;
   };
   if(step==0){
    if(!video->actualSwaps()||!cue.exact||get("video-params/w")!="3840")return;
    serial=loadedSerial();cmd("set","pause","yes");stable=now;step=1;return;
   }
   if(step==1){
    if(get("pause")!="yes"||now-stable<350||!cue.exact)return;
    uploads=video->testEdgeUploads();epoch=video->presentedEpoch();swaps=video->actualSwaps();plane=video->videoPlaneName();
    decoded=get("decoded-video-frames").toULongLong();seeks=get("seek-count").toULongLong();pos=get("time-pos").toDouble();
    video->setFixedSize(320,180);step=2;return;
   }
   if(get("pause")!="yes"||video->testEdgeUploads()!=uploads||video->presentedEpoch()!=epoch||video->actualSwaps()!=swaps||
      video->videoPlaneName()!=plane||get("decoded-video-frames").toULongLong()!=decoded||get("seek-count").toULongLong()!=seeks||
      qAbs(get("time-pos").toDouble()-pos)>.02){finish(false,"resize changed paused video identity or decoded/searched again");return;}
   if(step==2){
    if(cue.target!=QSize(320,180)||!cue.exact||!cue.bytes)return;
    if(!centered(cue)||cue.crop!=expectedSmall||cue.bytes!=4ull*expectedSmall.width()*expectedSmall.height()){
     finish(false,"small authored crop differs from independent libass oracle");return;
    }
    small=cue;video->setFixedSize(480,270);step=3;return;
   }
   if(step==3){
    if(cue.target!=QSize(480,270)||!cue.exact||cue.id==small.id)return;
    if(!centered(cue)||cue.crop!=expectedLarge||cue.bytes!=4ull*expectedLarge.width()*expectedLarge.height()||cue.bytes<=small.bytes){
     finish(false,"larger fitted authored crop differs from independent libass oracle");return;
    }
    large=cue;video->setFixedSize(480,340);stable=now;step=4;return;
   }
   if(step==4){
    if(cue.target!=QSize(480,340)||!cue.exact||now-stable<350)return;
    if(cue.id!=large.id||cue.crop!=large.crop||cue.rect!=large.rect||cue.bytes!=large.bytes){
     finish(false,"letterbox-only resize changed same authored pixels");return;
    }
    video->setFixedSize(400,225);video->setFixedSize(320,180);step=5;return;
   }
   if(step==5){
    if(cue.target!=QSize(320,180)||!cue.exact||cue.id==large.id)return;
    if(cue.crop!=small.crop||cue.rect!=small.rect||cue.bytes!=small.bytes){
     finish(false,"final coalesced small raster mismatch");return;
    }
    finish(true,"paused viewport resize only, same video and exact authored pixels");
   }
  });check->start(20);
 }
 void presentationFailureSelftest(const QString& file){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"||
     qEnvironmentVariable("MYVID_PRESENTATION_FAILURE_TEST")!="1"||QFileInfo(file).fileName()!="encoded-red.mkv"){
   QCoreApplication::exit(99);return;
  }
  open(file);auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();auto* check=new QTimer(this);
  connect(check,&QTimer::timeout,this,[this,check,elapsed,step=0,stable=qint64{},serial=quint64{},
      beforeEpoch=uint64_t{},beforeSwaps=uint64_t{},beforePaints=uint64_t{},beforeStale=uint64_t{},
      ticket=uint64_t{},settledSwaps=uint64_t{},settledPaints=uint64_t{}]()mutable{
   const auto now=elapsed->elapsed();
   auto finish=[&](bool ok,const char* reason){
    const auto p=video?video->testPresentationFailureProbe():Video::TestDrawProbe{};
    fprintf(stderr,"PRESENTATION_NATIVE_RETRY %s step=%d reason=%s failed=%d retry=%d cleared=%d recovered=%d upload=%llu epoch=%llu actualEpoch=%llu swaps=%llu\n",
      ok?"PASS":"FAIL",step,reason,p.failed,p.retry,p.cleared,p.recovered,
      static_cast<unsigned long long>(p.upload),static_cast<unsigned long long>(p.epoch),
      static_cast<unsigned long long>(video?video->presentedEpoch():0),static_cast<unsigned long long>(video?video->actualSwaps():0));
    check->stop();QCoreApplication::exit(ok?0:99);
   };
   if(now>20000){finish(false,"timeout");return;}
   if(!video||!loadedSerial())return;
   if(serial&&loadedSerial()!=serial){finish(false,"row changed");return;}
   if(step==0){
    if(video->actualSwaps()<2)return;
    serial=loadedSerial();cmd("set","pause","yes");stable=now;step=1;return;
   }
   if(step==1){
    if(get("pause")!="yes"||now-stable<250)return;
    beforeEpoch=video->presentedEpoch();beforeSwaps=video->actualSwaps();beforePaints=video->presentedFrames();beforeStale=video->staleSeekPaints();
    if(!video->armPresentationFailureSelftest()){finish(false,"fault not armed");return;}
    ticket=cmd("seek","2.000","absolute+exact");if(!ticket){finish(false,"seek denied");return;}step=2;return;
   }
   if(step==2){
    const auto p=video->testPresentationFailureProbe();
    if(p.failed&&(!p.retry||!p.cleared)){finish(false,"failed draw kept receipt or lost retry");return;}
    if(get("seek-outcome")=="failed"){finish(false,"seek failed");return;}
    if(get("seek-ticket").toULongLong()!=ticket||get("seek-outcome")!="presented"||video->seekingFrame())return;
    if(!p.failed||!p.recovered||p.epoch==beforeEpoch||video->presentedEpoch()!=p.epoch||
       video->testEdgeUploads()!=p.upload||video->actualSwaps()!=beforeSwaps+1||video->presentedFrames()!=beforePaints+1||
       video->staleSeekPaints()!=beforeStale||qAbs(video->presentedPts()-2.0)>.035){
     finish(false,"not one current retained-texture presentation");return;
    }
    settledSwaps=video->actualSwaps();settledPaints=video->presentedFrames();stable=now;step=3;return;
   }
   if(get("pause")!="yes"||video->actualSwaps()!=settledSwaps||video->presentedFrames()!=settledPaints){
    finish(false,"paused receipt repeated");return;
   }
   if(now-stable>=300)finish(true,"same upload/epoch, one real swap");
  });check->start(15);
 }
 void ambientStaticRetrySelftest(const QString& first){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"||
     QFileInfo(first).fileName()!="encoded-red.mkv"||QFileInfo(first).canonicalFilePath()!=first){QCoreApplication::exit(97);return;}
  const auto second=qEnvironmentVariable("MYVID_AMBIENT_STATIC_SECOND");
  if(QFileInfo(second).fileName()!="encoded-green.mkv"||QFileInfo(second).canonicalFilePath()!=second||QFileInfo(second).absolutePath()!=QFileInfo(first).absolutePath()){QCoreApplication::exit(97);return;}
  ambient=true;resize(640,360);open(first);
  auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();auto* timer=new QTimer(this);
  connect(timer,&QTimer::timeout,this,[this,timer,elapsed,second,phase=0,surface=QPointer<Video>(),stamp=qint64{},stable=qint64{},lastProbe=qint64(-250),
      serial=quint64{},epoch=quint64{},uploads=quint64{},swaps=quint64{},attempts=0u,permits=0u,decoded=QString(),seek=QString(),pts=QString(),target=QSize(),sawFailure=false]()mutable{
   const auto now=elapsed->elapsed();
   auto finish=[&](bool ok,const char* reason){fprintf(stderr,"AMBIENT_STATIC_RETRY %s phase=%d reason=%s\n",ok?"PASS":"FAIL",phase,reason);timer->stop();QCoreApplication::exit(ok?0:97);};
   if(now>30000||now-stamp>18000){finish(false,"timeout");return;}
   if(!video||!loadedSerial())return;
   if(phase&&(!surface||surface!=video)){finish(false,"renderer replaced");return;}
   auto same=[&]{return loadedSerial()==serial&&video->presentedEpoch()==epoch&&video->testEdgeUploads()==uploads&&video->actualSwaps()==swaps&&
       get("decoded-video-frames")==decoded&&get("seek-count")==seek&&get("time-pos")==pts&&get("pause")=="yes";};
   if(phase==0){if(now-lastProbe<250)return;lastProbe=now;const auto probe=video->testEdgeProbe(false);if(!video->testEdgeReady()||!probe.read||!probe.glow)return;
    surface=video;if(!enqueueSources({second})){finish(false,"queue admission");return;}cmd("set","pause","yes");phase=1;stamp=now;stable=now;return;}
   if(phase==1||phase==6){if(get("pause")!="yes")return;if(!same()){
      serial=loadedSerial();epoch=video->presentedEpoch();uploads=video->testEdgeUploads();swaps=video->actualSwaps();decoded=get("decoded-video-frames");seek=get("seek-count");pts=get("time-pos");stable=now;return;}
    if(now-stable<400||!video->testEdgeReady())return;const auto probe=video->testEdgeProbe(false);if(!probe.read||!probe.glow)return;
    attempts=video->testEdgeProgramAttempts();permits=video->testEdgeStaticPermits();target=video->size()==QSize(480,270)?QSize(320,180):QSize(480,270);
    fprintf(stderr,"AMBIENT_STATIC_BEFORE serial=%llu epoch=%llu uploads=%llu swaps=%llu decoded=%s seek=%s time=%s target=%dx%d rgb=%d,%d,%d\n",
        (unsigned long long)serial,(unsigned long long)epoch,(unsigned long long)uploads,(unsigned long long)swaps,qPrintable(decoded),qPrintable(seek),qPrintable(pts),target.width(),target.height(),probe.red,probe.green,probe.blue);
    video->testFailEdgeProgramOnResize(phase==6?2:1);video->setFixedSize(target);phase=phase==6?7:2;stamp=now;return;}
   if(phase==4){
    // The original failure callback was queued before ambient disable,
    // actual widget hide and a different queued source were requested.
    // It cannot authorize a different frame or redraw when hidden.
    if(video->testEdgeStaticPermits()!=permits||video->presentationDemand()){finish(false,"stale callback or hidden redraw");return;}
    if(now-stamp<400)return;
    puts("AMBIENT_STATIC_STALE_DISABLE_HIDE_QUEUE_DENIED");show();video->setAmbient(true);cmd("set","pause","no");phase=5;stamp=now;return;
   }
   if(phase==5){
    if(now-lastProbe<250)return;lastProbe=now;const auto probe=video->testEdgeProbe(false);bool rowValid=false;const auto row=get("playlist-pos").toInt(&rowValid);
    if(!rowValid||row!=1||loadedSerial()==serial||video->presentedEpoch()==epoch||!video->testEdgeReady()||!probe.read||!probe.glow)return;
    cmd("set","pause","yes");phase=6;stamp=now;stable=now;return;
   }
   if(!same()){finish(false,"static media counters changed");return;}
   if(video->size()!=target)return;const auto probe=video->testEdgeProbe(false);
   if(!probe.read)return;
   const auto tries=video->testEdgeProgramAttempts();const auto failures=video->testEdgeFailures();
   if(failures==1&&tries==attempts+1&&!probe.glow&&!sawFailure){sawFailure=true;fprintf(stderr,"AMBIENT_STATIC_FAILURE same=1 ready=%d attempts=%u rgb=%d,%d,%d\n",video->testEdgeReady(),tries,probe.red,probe.green,probe.blue);}
   if(phase==2&&tries==attempts+2&&!failures&&video->testEdgeReady()&&probe.glow){
    if(video->testEdgeStaticPermits()!=permits+1){finish(false,"static retry count");return;}
    fprintf(stderr,"AMBIENT_STATIC_RECOVERED same=1 attempts=%u rgb=%d,%d,%d\n",tries,probe.red,probe.green,probe.blue);
    permits=video->testEdgeStaticPermits();attempts=tries;target=target==QSize(480,270)?QSize(320,180):QSize(480,270);
    video->testFailEdgeProgramOnResize();video->setFixedSize(target);phase=3;stamp=now;return;
   }
   if(phase==3&&failures==1&&tries==attempts+1&&!probe.glow){
    if(video->testEdgeStaticPermits()!=permits||get("playlist-count")!="2"){finish(false,"stale cancellation setup");return;}
    video->setAmbient(false);hide();cmd("playlist-play-index","1");cmd("set","pause","no");phase=4;stamp=now;return;
   }
   if(phase==7&&failures==2&&tries==attempts+2&&!video->testEdgeReady()&&!probe.glow){
    if(video->testEdgeStaticPermits()!=permits+1){finish(false,"terminal retry count");return;}
    if(now-stamp<400)return;
    puts("AMBIENT_STATIC_TERMINAL_TWO_FAILURES_NO_LOOP");finish(true,"same paused frame, stale cancellation, terminal bounded retry");return;
   }
   if(now-stamp>=1500){fprintf(stderr,"AMBIENT_STATIC_STUCK same=1 saw_failure=%d ready=%d failures=%u attempts=%u rgb=%d,%d,%d\n",sawFailure,video->testEdgeReady(),failures,tries,probe.red,probe.green,probe.blue);finish(false,"static edge did not recover");}
  });timer->start(10);
 }
 void ambientQueueSelftest(const QString& first){
  if(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"){QCoreApplication::exit(97);return;}
  const auto second=qEnvironmentVariable("MYVID_AMBIENT_QUEUE_SECOND"),external=qEnvironmentVariable("MYVID_AMBIENT_QUEUE_EXTERNAL");
  const auto directory=QFileInfo(first).absolutePath();
  if(QFileInfo(first).fileName()!="encoded-red.mkv"||QFileInfo(second).fileName()!="encoded-green.mkv"||
     QFileInfo(external).fileName()!="external-blue.mkv"||QFileInfo(second).absolutePath()!=directory||QFileInfo(external).absolutePath()!=directory){QCoreApplication::exit(97);return;}
  ambient=true;resize(640,360);open(first);
  auto elapsed=std::make_shared<QElapsedTimer>();elapsed->start();auto check=new QTimer(this);
  connect(check,&QTimer::timeout,this,[this,check,elapsed,second,external,step=0,surface=QPointer<Video>(),serial=quint64{},epoch=quint64{},swaps=quint64{},
      stageStart=qint64{},stageFrame=qint64(-1),lastProbe=qint64(-250),programAttempts=0u]()mutable{
   const auto now=elapsed->elapsed();
   auto finish=[&](bool ok){fprintf(stderr,"AMBIENT_QUEUE_RETRY %s step=%d failures=%u ready=%d\n",ok?"PASS":"FAIL",step,video?video->testEdgeFailures():0,video&&video->testEdgeReady());check->stop();QCoreApplication::exit(ok?0:97);};
   auto advance=[&](int next){fprintf(stderr,"AMBIENT_QUEUE_STAGE from=%d to=%d ms=%lld\n",step,next,static_cast<long long>(now));step=next;stageStart=now;stageFrame=-1;};
   auto select=[&](int row){serial=loadedSerial();epoch=video->presentedEpoch();swaps=video->actualSwaps();cmd("playlist-play-index",QString::number(row));};
   const int expected=step==5?1:step==10?2:step==13?0:-1;
   bool rowValid=false;const int row=get("playlist-pos").toInt(&rowValid);
   const bool serialOk=loadedSerial()!=serial&&loadedSerial(),rowOk=expected>=0&&rowValid&&row==expected;
   const bool epochOk=video&&video->presentedEpoch()!=epoch&&video->presentedEpoch();
   const bool swapsOk=video&&video->actualSwaps()>swaps;
   const bool switched=serialOk&&rowOk&&epochOk&&swapsOk;
   if(video&&video->actualSwaps()&&(expected<0||switched)&&stageFrame<0)stageFrame=now;
   if(now>120000||now-stageStart>25000||(stageFrame>=0&&now-stageFrame>20000)){finish(false);return;}
   if(!video||!loadedSerial())return;
   if(surface&&video!=surface){finish(false);return;}
   // Check failure transitions at the original cadence. Pixel/state probes
   // are separately throttled across all stages (no cached stale glow).
   const bool wantsProbe=step==0||step==2||step==5||step==9||step==10||step==12||step==13;
   auto probe=Video::TestEdgeProbe{};bool sampled=false;
   if(wantsProbe&&now-lastProbe>=250){
    lastProbe=now;sampled=true;probe=video->testEdgeProbe(step==10||step==12);
    fprintf(stderr,"AMBIENT_QUEUE_PROBE step=%d ms=%lld row=%d row_valid=%d expected=%d serial=%llu prior_serial=%llu serial_ok=%d epoch=%llu prior_epoch=%llu epoch_ok=%d swaps=%llu prior_swaps=%llu swaps_ok=%d row_ok=%d uploads=%llu ready=%d failures=%u geometry=%d target=%dx%d margin=%.3f xy=%d,%d read=%d rgb=%d,%d,%d glow=%d state=%d depth=%d,%d confidence=%d,%d\n",
      step,static_cast<long long>(now),row,rowValid,expected,
      static_cast<unsigned long long>(loadedSerial()),static_cast<unsigned long long>(serial),serialOk,
      static_cast<unsigned long long>(video->presentedEpoch()),static_cast<unsigned long long>(epoch),epochOk,
      static_cast<unsigned long long>(video->actualSwaps()),static_cast<unsigned long long>(swaps),swapsOk,rowOk,
      static_cast<unsigned long long>(video->testEdgeUploads()),video->testEdgeReady(),video->testEdgeFailures(),
      probe.geometry,probe.width,probe.height,probe.margin,probe.x,probe.y,probe.read,probe.red,probe.green,probe.blue,probe.glow,
      probe.state,probe.depth[0],probe.depth[1],probe.confidence[0],probe.confidence[1]);
   }
   auto glow=[&]{return sampled&&video->testEdgeReady()&&probe.glow;};
   if(step==0){if(!glow())return;surface=video;programAttempts=video->testEdgeProgramAttempts();if(!programAttempts){finish(false);return;}enqueueSources(media_sources::arguments({second,external}).values);video->testFailNextEdgeProgram();advance(1);return;}
   if(step==1){if(video->testEdgeFailures()!=1)return;if(video->testEdgeProgramAttempts()!=programAttempts+1){finish(false);return;}advance(2);return;}
   if(step==2){if(!glow())return;if(video->testEdgeProgramAttempts()!=programAttempts+2){finish(false);return;}std::puts("AMBIENT_QUEUE_PROGRAM_FACTORY_RECOVERED");std::puts("AMBIENT_QUEUE_SINGLE_FAILURE_RECOVERED");video->testFailNextEdge();advance(3);return;}
   if(step==3){if(video->testEdgeFailures()!=1)return;video->testFailNextEdge();advance(4);return;}
   if(step==4){if(!video->testEdgeExhausted()||get("playlist-count")!="3")return;select(1);advance(5);return;}
   if(step==5){if(!switched||!glow())return;if(video->testEdgeProgramAttempts()!=programAttempts+2){finish(false);return;}std::puts("AMBIENT_QUEUE_SAME_RASTER_REBOUND");video->testFailNextEdge();advance(6);return;}
   if(step==6){if(video->testEdgeFailures()!=1)return;video->testFailNextEdge();advance(7);return;}
   if(step==7){if(!video->testEdgeExhausted())return;video->setAmbient(false);advance(8);return;}
   if(step==8){if(video->testEdgeReady())return;video->setAmbient(true);advance(9);return;}
   if(step==9){if(!glow())return;std::puts("AMBIENT_QUEUE_EXPLICIT_ENABLE_RECOVERED");select(2);advance(10);return;}
   if(step==10){if(!switched||!glow())return;std::puts("AMBIENT_QUEUE_DIFFERENT_RASTER_EXTERNAL");video->testFailNextEdge();advance(11);return;}
   if(step==11){if(video->testEdgeFailures()!=1)return;video->testFailNextEdge();advance(12);return;}
   if(step==12){if(!video->testEdgeExhausted()||!sampled)return;if(!probe.glow){finish(false);return;}std::puts("AMBIENT_QUEUE_EXTERNAL_FALLBACK_PASS");select(0);advance(13);return;}
   if(step==13&&switched&&glow())finish(true);
  });check->start(15);
 }
 void blankStorageSelftest(const QString& first){
  const auto second=qEnvironmentVariable("MYVID_BLANK_STORAGE_SECOND");const QUrl url(second);
  const QString dir=QStringLiteral("/dev/shm/myvid-blank-fixtures");
  const QString release=dir+QStringLiteral("/release"),requested=dir+QStringLiteral("/requested");
  if(qEnvironmentVariableIntValue("MYVID_ISOLATED_TEST")!=1||qEnvironmentVariable("QT_QPA_PLATFORM")!="wayland"||
     first!=dir+QStringLiteral("/encoded-red.mkv")||QFileInfo(first).canonicalFilePath()!=first||
     url.scheme()!=QStringLiteral("http")||url.host()!=QStringLiteral("127.0.0.1")||url.port()<1||url.port()>65535||
     url.path()!=QStringLiteral("/encoded-lime.mkv")||url.hasQuery()||url.hasFragment()||!url.userInfo().isEmpty()||
     QFileInfo::exists(release)||QFileInfo(release).isSymLink()||QFileInfo::exists(requested)||QFileInfo(requested).isSymLink()){QCoreApplication::exit(98);return;}
  ambient=true;resize(640,360);open(first);
  auto clock=std::make_shared<QElapsedTimer>();clock->start();auto* check=new QTimer(this);
  connect(check,&QTimer::timeout,this,[this,check,clock,second,release,requested,step=0,started=qint64(0),
    lastProbe=qint64(-250),oldTexture=GLuint(0),oldEpoch=quint64(0),oldSerial=quint64(0),oldSwaps=quint64(0),
    blankPaints=quint64(0),planeBytes=quint64(0),seekCount=quint64(0),ticket=quint64(0),surface=QPointer<Video>()]()mutable{
   const auto now=clock->elapsed();
   auto done=[&](bool ok){fprintf(stderr,"VID_BLANK_STORAGE %s step=%d ms=%lld\n",ok?"PASS":"FAIL",step,static_cast<long long>(now));check->stop();QCoreApplication::exit(ok?0:98);};
   auto advance=[&](int n){step=n;started=now;};
   if(now>80000||now-started>18000){done(false);return;}
   if(!video)return;if(surface&&surface!=video){done(false);return;}
   const auto m=video->memoryMetrics();auto value=[&](const char* key){return m.value(QString::fromLatin1(key)).toULongLong();};
   const auto planes=value("video_plane_nominal_bytes"),effects=value("total_effect_nominal_bytes"),subtitle=value("subtitle_nominal_bytes");
   auto probe=[&](bool blank){if(now-lastProbe<250)return Video::TestEdgeProbe{};lastProbe=now;return video->testEdgeProbe(false,blank);};
   if(step==0){if(!loadedSerial()||video->actualSwaps()<2||!planes||!effects||!video->testEdgeReady()||!value("current_frame_valid")||value("frame_imported_dmabuf")||!value("frame_ten_bit")||!value("frame_layout"))return;
    const auto color=probe(false);if(!color.read||!color.glow||color.red<=color.green+12)return;
    surface=video;planeBytes=planes;oldTexture=video->videoPlaneName();oldEpoch=video->presentedEpoch();oldSerial=loadedSerial();cmd("set","pause","yes");advance(1);return;}
   if(step==1){if(get("pause")!="yes"||now-started<600)return;
    if(!value("current_frame_valid")||planes!=planeBytes||video->videoPlaneName()!=oldTexture||video->presentedEpoch()!=oldEpoch){done(false);return;}
    std::puts("VID_BLANK_PAUSED_STILL_RETAINED");seekCount=get("seek-count").toULongLong();ticket=cmd("seek","2.000","absolute+exact");if(!ticket){done(false);return;}advance(2);return;}
   if(step==2){if(planes!=planeBytes||video->videoPlaneName()!=oldTexture){done(false);return;}
    if(get("seek-ticket").toULongLong()!=ticket||get("seek-outcome")!="presented"||video->presentedEpoch()==oldEpoch||video->seekingFrame())return;
    if(!value("current_frame_valid")||get("pause")!="yes"||get("seek-count").toULongLong()!=seekCount+1||qAbs(video->presentedPts()-2.)>.13){done(false);return;}
    std::puts("VID_BLANK_PAUSED_SEEK_RETAINED");oldEpoch=video->presentedEpoch();oldSwaps=video->actualSwaps();blankPaints=video->testBlankPaints();
    open(second);advance(3);return;}
   if(step==3){if(video->testBlankPaints()<=blankPaints||value("current_frame_valid")||planes||effects||subtitle||video->videoPlaneName()||video->actualSwaps()!=oldSwaps)return;
    const auto pixel=probe(true);if(!pixel.read)return;if(pixel.red||pixel.green||pixel.blue){done(false);return;}
    std::puts("VID_BLANK_STALE_PLANES_RETIRED");blankPaints=video->testBlankPaints();video->update();advance(4);return;}
   if(step==4){if(value("current_frame_valid")||planes||effects||subtitle||video->videoPlaneName()||video->actualSwaps()!=oldSwaps){done(false);return;}
    if(now-started<650||video->testBlankPaints()<=blankPaints||!QFileInfo(requested).isFile()||QFileInfo(requested).isSymLink())return;
    const auto pixel=probe(true);if(!pixel.read)return;if(pixel.red||pixel.green||pixel.blue){done(false);return;}
    std::puts("VID_BLANK_STABLE_NO_REALLOCATION");QFile gate(release);if(!gate.open(QIODevice::WriteOnly|QIODevice::NewOnly)||gate.write("release\n")!=8){done(false);return;}gate.close();cmd("set","pause","no");advance(5);return;}
   if(step==5){if(loadedSerial()==oldSerial||!loadedSerial()||video->presentedEpoch()==oldEpoch||video->actualSwaps()<=oldSwaps||!value("current_frame_valid")||planes!=planeBytes||!effects||!video->testEdgeReady())return;
    const auto color=probe(false);if(!color.read||!color.glow||color.green<=color.red+12)return;
    std::puts("VID_BLANK_REPLACEMENT_FRAME_AND_AMBIENCE_PASS");done(true);}
  });check->start(25);
 }
 void selftest(const QString& file,qint64 processStartedNs){
  if(qEnvironmentVariableIntValue("MYVID_BLANK_STORAGE_TEST")==1){blankStorageSelftest(file);return;}
  if(qEnvironmentVariable("MYVID_MIXED_LIFECYCLE_TEST")=="1"){ambientHiddenQueueSelftest(file,true);return;}
  if(qEnvironmentVariable("MYVID_HIDDEN_QUEUE_TEST")=="1"){ambientHiddenQueueSelftest(file);return;}
  if(qEnvironmentVariable("MYVID_ASS_VIEWPORT_TEST")=="1"){authoredViewportSelftest(file);return;}
  if(qEnvironmentVariable("MYVID_PRESENTATION_FAILURE_TEST")=="1"){presentationFailureSelftest(file);return;}
  if(qEnvironmentVariable("MYVID_AMBIENT_STATIC_RETRY_TEST")=="1"){ambientStaticRetrySelftest(file);return;}
  if(qEnvironmentVariable("MYVID_AMBIENT_QUEUE_TEST")=="1"){ambientQueueSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_ARCHIVE_DISPATCH_TEST")){archiveDispatchSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_EXPOSURE_TEST")){exposureSelftest(file);return;}
  if(qEnvironmentVariable("MYVID_SUBTITLE_TINT_TEST")=="1"){subtitleFootprintSelftest();return;}
  if(qEnvironmentVariable("MYVID_COMPACT_STATIC_RETRY_TEST")=="1"){compactStaticRetrySelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_BLUR_TEST")){blurSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_PRESSURE_NEXT")){cachePressureSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_RECOVERY_GATE")){recoverySelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_SUBTITLE_SEARCH_TEST")){subtitlePanelSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_SYSTEM_THEME_TEST")){systemThemeSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_EXTREME_LAYOUT_TEST")){extremeLayoutSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_LAYOUT_TEST")){layoutSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_WHEEL_TEST")){wheelSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_QUEUE_TEST_URL")){queueSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_SUBTITLE_OUTLINE_PREFS_TEST")){subtitleOutlinePrefsSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_PREFS_TEST")){prefsSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_CONTROL_TEST")){controlsSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_TOOLTIP_TEST")){tooltipSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_IDLE_WAKE_TEST")){idleWakeSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_MEMORY_TEST")){memoryCleanupSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_SEEK_TEST")){seekSelftest(file);return;}
  if(qEnvironmentVariableIsSet("MYVID_PERF_TEST")){performanceSelftest(file,processStartedNs);return;}
  QKeyEvent altDown(QEvent::KeyPress,Qt::Key_Alt,Qt::AltModifier),altUp(QEvent::KeyRelease,Qt::Key_Alt,Qt::NoModifier);
  eventFilter(video?static_cast<QWidget*>(video):videoHost,&altDown);eventFilter(video?static_cast<QWidget*>(video):videoHost,&altUp);bool shown=bool(inlinePopup);
  eventFilter(video?static_cast<QWidget*>(video):videoHost,&altDown);eventFilter(video?static_cast<QWidget*>(video):videoHost,&altUp);
  if(!shown||inlinePopup){QCoreApplication::exit(4);return;}
  changeVolume(5);
  open(file);
  auto elapsed=new QElapsedTimer;elapsed->start();
  auto check=new QTimer(this);
  connect(check,&QTimer::timeout,this,[this,check,elapsed,
      phase=0,generation=quint64{0},pausedPosition=0.0,phaseTime=qint64{0}]() mutable {
   double pos=get("time-pos").toDouble();
   const auto now=elapsed->elapsed();
   if(now>15000){
    fprintf(stderr,"SELFTEST timeout phase=%d path=%s position=%.3f video=%s audio=%s\n",phase,qPrintable(get("path")),pos,
      qPrintable(get("decoded-video-frames")),qPrintable(get("played-audio-frames")));
    check->stop();delete elapsed;QCoreApplication::exit(3);return;
   }
   if(phase==0){
    const bool nativeReady=loadedSerial()&&pos>0.5&&get("video-params/w").toInt()>0&&
       get("decoded-video-frames").toULongLong()>1&&
       get(QA_ENV_SET("MYVID_HEADLESS_TEST")&&!qEnvironmentVariableIsSet("MYVID_ISOLATED_TEST")?
           "decoded-audio-frames":"played-audio-frames").toULongLong()>0&&
       (QA_ENV_SET("MYVID_HEADLESS_TEST")||(video&&video->presentedFrames()>1));
    if(!nativeReady)return;
    generation=loadedSerial();testKey(Qt::Key_Space);phase=1;return;
   }
   if(loadedSerial()!=generation){check->stop();delete elapsed;QCoreApplication::exit(24);return;}
   if(phase==1){
    if(get("pause")!="yes")return;
    pausedPosition=pos;phaseTime=now;phase=2;return;
   }
   if(phase==2){
    if(now-phaseTime<350)return;
    if(get("pause")!="yes"||qAbs(pos-pausedPosition)>0.15){check->stop();delete elapsed;QCoreApplication::exit(25);return;}
    testKey(Qt::Key_Space);phase=3;return;
   }
   if(get("pause")=="no"&&pos>pausedPosition+0.1){
    if(get("sid")=="no"||get("sid").isEmpty())testKey(Qt::Key_J);
    setSpeed(10);QElapsedTimer inputLatency;inputLatency.start();testKey(Qt::Key_D);testKey(Qt::Key_D);testKey(Qt::Key_D);testKey(Qt::Key_S);testKey(Qt::Key_D);if(speedButton->text()!="1.3×"){QCoreApplication::exit(5);return;}fprintf(stderr,"Immediate speed UI: %lld us for five inputs\n",static_cast<long long>(inputLatency.nsecsElapsed()/1000));testKey(Qt::Key_BracketRight);testKey(Qt::Key_BracketRight);
    auto wasMuted=get("mute");testKey(Qt::Key_M);if(get("mute")==wasMuted){QCoreApplication::exit(11);return;}testKey(Qt::Key_M);if(get("mute")!=wasMuted){QCoreApplication::exit(11);return;}
    testKey(Qt::Key_Backspace);if(controlModel.speed()!=10){QCoreApplication::exit(11);return;}testKey(Qt::Key_Plus);testKey(Qt::Key_Minus);if(controlModel.speed()!=10){QCoreApplication::exit(11);return;}setSpeed(13);
    testKey(Qt::Key_Down);testKey(Qt::Key_Up);
    changeVolume(100);
    const int oldLines=QApplication::wheelScrollLines();QApplication::setWheelScrollLines(7);
    auto wheelInput=[&](int angle,int pixel){QWheelEvent wheel(QPointF(10,10),QPointF(10,10),QPoint(0,pixel),QPoint(0,angle),Qt::NoButton,Qt::NoModifier,Qt::NoScrollPhase,false);wheel.ignore();QApplication::sendEvent(video?static_cast<QWidget*>(video):videoHost,&wheel);};
    wheelInput(120,70);const bool single=volume->value()==105;
    for(int i=0;i<3;++i)wheelInput(40,0);
    QApplication::setWheelScrollLines(oldLines);
    if(!single||volume->value()!=110){QCoreApplication::exit(6);return;}
    changeVolume(0);
    for(int i=0;i<20;++i)wheelInput(120,15);
    if(volume->value()!=100){QCoreApplication::exit(6);return;}
    for(int i=0;i<20;++i)wheelInput(-120,-15);
    if(volume->value()!=0){QCoreApplication::exit(6);return;}
    changeVolume(250);if(volume->value()!=200){QCoreApplication::exit(6);return;}if(QA_ENV_SET("MYVID_HEADLESS_TEST")){setSubtitleScale(1.5);setSubtitlePosition(65);}
    setAudioDelay(250);cmd("set","saturation","15");cmd("seek","2","absolute+exact");controlModel.retryStart(5);speedTimer.start(100);
    check->stop();
    if(qEnvironmentVariableIsSet("MYVID_TEST_EXTERNAL_AUDIO"))cmd("audio-add",qEnvironmentVariable("MYVID_TEST_EXTERNAL_AUDIO"),"select");
    if(qEnvironmentVariableIsSet("MYVID_TEST_EXTERNAL_SUB"))cmd("sub-add",qEnvironmentVariable("MYVID_TEST_EXTERNAL_SUB"),"select");
    if(qEnvironmentVariableIsSet("MYVID_TEST_AUTOHIDE")){if(!canHideControls()){QCoreApplication::exit(12);return;}bar->hide();positionBar();reveal();if(!bar->isVisible()){QCoreApplication::exit(12);return;}}
    if(qEnvironmentVariableIsSet("MYVID_TEST_POPUP")){const bool wantFullscreen=!isFullScreen();fullButton->click();QTimer::singleShot(200,this,[this,wantFullscreen]{fprintf(stderr,"Fullscreen state: %d, expected: %d\n",isFullScreen(),wantFullscreen);if(isFullScreen()!=wantFullscreen){QCoreApplication::exit(7);return;}fullButton->click();QTimer::singleShot(250,this,[this]{adjustments();QTimer::singleShot(150,this,[this]{if(!effectPopup||!effectPopup->isVisible()){QCoreApplication::exit(8);return;}grab().save(qEnvironmentVariable("MYVID_TEST_POPUP"));closeInline();});});});}
    if(qEnvironmentVariableIsSet("MYVID_TEST_FILE_PANEL"))QTimer::singleShot(1200,this,[this]{files();});
    if(qEnvironmentVariableIsSet("MYVID_TEST_SUB_DIALOG")){if(qEnvironmentVariableIsSet("MYVID_TEST_POPUP"))QTimer::singleShot(750,this,[this]{subtitleSettings();});else subtitleSettings();}
    if(qEnvironmentVariableIsSet("MYVID_TEST_SCREENSHOT")){grab().save(qEnvironmentVariable("MYVID_TEST_SCREENSHOT"));}
    if(qEnvironmentVariableIsSet("MYVID_TEST_MENU"))contextMenu(videoHost->mapToGlobal(QPoint(300,400)));
    QTimer::singleShot(qEnvironmentVariableIsSet("MYVID_TEST_FILE_PANEL")?2600:1800,this,[this,elapsed,generation]{
     bool externalAudio=false,externalSub=false;for(auto v:tracksSnapshot){auto o=v.toObject();if(o.value("external").toBool()){externalAudio|=o.value("type")=="audio";externalSub|=o.value("type")=="sub";}}bool singleWindow=true;for(auto w:QApplication::topLevelWidgets())if(w!=this&&w->isVisible())singleWindow=false;bool ok=singleWindow&&loadedSerial()==generation&&!get("audio-codec").isEmpty()&&(!qEnvironmentVariableIsSet("MYVID_TEST_FRAME")||(video&&video->testPresentation()))&&(!qEnvironmentVariableIsSet("MYVID_TEST_EXTERNAL_AUDIO")||externalAudio)&&(!qEnvironmentVariableIsSet("MYVID_TEST_EXTERNAL_SUB")||externalSub)&&(!qEnvironmentVariableIsSet("MYVID_TEST_PLAYLIST_COUNT")||get("playlist-count").toInt()==qEnvironmentVariableIntValue("MYVID_TEST_PLAYLIST_COUNT"))&&(!qEnvironmentVariableIsSet("MYVID_TEST_SUB_DIALOG")||(get("sub-ass-override")=="force"&&qAbs(get("sub-scale").toDouble()-1.5)<0.01&&get("sub-pos").toDouble()==65))&&get("time-pos").toDouble()>2&&qAbs(get("speed").toDouble()-1.3)<0.01&&qAbs(get("sub-delay").toDouble()-0.2)<0.001&&(!QA_ENV_SET("MYVID_HEADLESS_TEST")||(qAbs(get("sub-scale").toDouble()-1.5)<0.01&&get("sub-pos").toDouble()==65))&&get("saturation").toDouble()==15&&qAbs(get("audio-delay").toDouble()-0.25)<0.001&&get("volume").toDouble()==(QA_ENV_SET("MYVID_QUIET_TEST")?5:200)&&get("audio-pitch-correction")=="yes"&&get("sid")!="no"&&!get("sid").isEmpty();
     fprintf(stderr,"SELFTEST %d position=%s hwdec=%s video=%s audio=%s subtitle=%s speed=%s delay=%s saturation=%s pitch=%s\n",ok,qPrintable(get("time-pos")),qPrintable(get("hwdec-current")),qPrintable(get("video-params/w")),qPrintable(get("audio-codec")),qPrintable(get("sid")),qPrintable(get("speed")),qPrintable(get("sub-delay")),qPrintable(get("saturation")),qPrintable(get("audio-pitch-correction")));
     if(!ok)fprintf(stderr,"SELFTEST detail windows=%d generation=%llu/%llu style=%s scale=%s sub-pos=%s audio-delay=%s volume=%s\n",singleWindow,static_cast<unsigned long long>(loadedSerial()),static_cast<unsigned long long>(generation),qPrintable(get("sub-ass-override")),qPrintable(get("sub-scale")),qPrintable(get("sub-pos")),qPrintable(get("audio-delay")),qPrintable(get("volume")));
     delete elapsed;QCoreApplication::exit(ok?0:2);
    });
   }
  });check->start(100);
 }
#endif
};
#ifdef MYVID_QA
// Launcher-only acceptance: never start the backend, window, DBus or GL.
static int launcherAssetSelftest(const QString& root){
 if(!QDir::isAbsolutePath(root)||QGuiApplication::platformName()!="offscreen")return 88;
 const auto canonical=QDir(root).filePath("hicolor/scalable/apps/myvid.svg");
 const auto alias=QDir(root).filePath("hicolor/scalable/apps/myvid-player.svg");
 const QFileInfo aliasInfo(alias),canonicalInfo(canonical);
 if(!aliasInfo.isSymLink()||!canonicalInfo.isFile()||canonicalInfo.isSymLink()||
    aliasInfo.canonicalFilePath()!=canonicalInfo.canonicalFilePath())return 89;
 QFile embedded(":/myvid.svg"),package(canonical),aliasFile(alias);
 if(!embedded.open(QIODevice::ReadOnly)||!package.open(QIODevice::ReadOnly)||!aliasFile.open(QIODevice::ReadOnly))return 90;
 const auto bytes=embedded.readAll();
 if(bytes.isEmpty()||bytes!=package.readAll()||bytes!=aliasFile.readAll())return 91;
 QIcon::setThemeSearchPaths({root});QIcon::setFallbackSearchPaths({});
 QIcon::setFallbackThemeName("hicolor");QIcon::setThemeName("hicolor");
 const QIcon resource(":/myvid.svg"),canonicalIcon(canonical),menu=QIcon::fromTheme("myvid-player");
 if(menu.isNull()||!QIcon::hasThemeIcon("myvid-player"))return 92;
 for(int n:{16,32,64}){
  const QSize size(n,n);
  auto image=[&](const QIcon& icon){return icon.pixmap(size).toImage().convertToFormat(QImage::Format_ARGB32);};
  const auto reference=image(resource),named=image(menu),file=image(canonicalIcon);
  if(reference.size()!=size||named!=reference||file!=reference)return 93;
  bool glyph=false,tile=false,cutout=false;
  for(int y=0;y<n;++y)for(int x=0;x<n;++x){
   const auto px=reference.pixelColor(x,y);
   glyph|=px.alpha()==255&&px.red()>=230&&px.green()>=230&&px.blue()>=230;
   tile|=px.alpha()==255&&px.red()==14&&px.green()==14&&px.blue()==14;
   cutout|=px.alpha()==0;
  }
  if(!glyph||!tile||!cutout)return 94;
 }
 std::puts("MYVID_LAUNCHER_ASSET_PASS 16 32 64 canonical alias embedded");
 return 0;
}
// Isolated artwork acceptance; generated colors only, no backend, bus or GL.
static int artworkStorageSelftest(const QString& runtime){
 if(QGuiApplication::platformName()!="offscreen"||!MprisArtwork::isVolatileRuntime(runtime))return 95;
 QTemporaryDir fixture(QDir(runtime).filePath("myvid-art-test-XXXXXX"));
 if(!fixture.isValid()||!MprisArtwork::isVolatileRuntime(fixture.path()))return 96;
 QDir root(fixture.path());
 const auto entries=[&](const QString& path){return QDir(path).entryList(QDir::AllEntries|QDir::NoDotAndDotDot|QDir::Hidden|QDir::System,QDir::Name);};
 const auto bytes=[](const QString& path){QFile f(path);return f.open(QIODevice::ReadOnly)?f.readAll():QByteArray();};
 const auto local=[](const QString& url){return QUrl(url).toLocalFile();};
 const auto installed=root.filePath("installed.svg");
 {QFile f(installed);const auto svg=bytes(":/myvid.svg");if(svg.isEmpty()||!f.open(QIODevice::WriteOnly)||f.write(svg)!=svg.size())return 97;}
 const auto fallbackUrl=QUrl::fromLocalFile(installed).toString();
 const auto original=entries(root.absolutePath());
 QImage red(16,16,QImage::Format_ARGB32),green(16,16,QImage::Format_ARGB32),blue(16,16,QImage::Format_ARGB32);
 red.fill(Qt::red);green.fill(Qt::green);blue.fill(Qt::blue);
 {MprisArtwork idle(root.absolutePath(),installed);if(idle.canPreview()||entries(root.absolutePath())!=original)return 98;}
 if(entries(root.absolutePath())!=original)return 98;
 for(const auto& missing:{root.filePath("missing"),QString()}){
  MprisArtwork invalid(missing,installed),noIcon(missing,root.filePath("absent.svg"));
  if(invalid.fallback()!=fallbackUrl||invalid.canPreview()||!invalid.preview(1,red).isEmpty()||
     !noIcon.fallback().isEmpty()||entries(root.absolutePath())!=original)return 99;
 }
 if(!root.mkdir("insecure")||!QFile::setPermissions(root.filePath("insecure"),QFileDevice::ReadOwner|QFileDevice::WriteOwner|QFileDevice::ExeOwner|QFileDevice::ReadGroup|QFileDevice::ExeGroup)||
    !QFile::link(root.absolutePath(),root.filePath("alias")))return 100;
 for(const auto& invalid:{root.filePath("insecure"),root.filePath("alias")}){
  const auto before=entries(root.absolutePath());
  MprisArtwork art(invalid,installed);
  if(art.fallback()!=fallbackUrl||art.canPreview()||!art.preview(1,red).isEmpty()||entries(root.absolutePath())!=before)return 101;
 }
 if(!QFile::remove(root.filePath("alias"))||!root.rmdir("insecure"))return 102;
 QString cacheDir;
 {
  MprisArtwork art(root.absolutePath(),installed);
  const auto fallback=local(art.fallback());cacheDir=QFileInfo(fallback).absolutePath();
  const auto fallbackBytes=bytes(fallback);
  if(fallbackBytes.isEmpty()||QImage(fallback).size()!=QSize(128,128)||!art.canPreview()||
     !MprisArtwork::isVolatileRuntime(cacheDir)||QFileInfo(cacheDir).absolutePath()!=root.absolutePath()||
     local(art.fallback())!=fallback||bytes(fallback)!=fallbackBytes)return 103;
  const auto one=local(art.preview(1,red));const auto oneBytes=bytes(one);
  if(oneBytes.isEmpty()||QImage(one).size()!=red.size()||
     local(art.preview(1,blue))!=one||bytes(one)!=oneBytes)return 104;
  const auto two=local(art.preview(2,green));
  if(two.isEmpty()||bytes(two).isEmpty()||!QFile::exists(one))return 105;
  const auto three=local(art.preview(3,blue));
  if(three.isEmpty()||bytes(three).isEmpty()||QFile::exists(one)||!QFile::exists(two)||
     entries(cacheDir)!=QStringList({"2.jpg","3.jpg","fallback.png"}))return 106;
  // Force a real post-encode, post-preflight atomic-rename failure.
  // The previously advertised images must survive, and the temporary
  // encoded payload must be removed. This is stronger than merely
  // obstructing the destination before preflight.
  QDir cache(cacheDir);
  struct Collision {QString directory;bool inserted=false;};
  Collision collision{cacheDir};
  auto collide=+[](void* data){auto* c=static_cast<Collision*>(data);c->inserted=QDir(c->directory).mkdir("4.jpg");};
  const auto twoBytes=bytes(two),threeBytes=bytes(three);
  if(!art.previewForTest(4,red,collide,&collision).isEmpty()||!collision.inserted||
     bytes(two)!=twoBytes||bytes(three)!=threeBytes||
     !cache.rmdir("4.jpg")||entries(cacheDir)!=QStringList({"2.jpg","3.jpg","fallback.png"}))return 107;
  // Force old retirement failure after a complete candidate has committed.
  // Suppress/roll back that candidate, preserve the current bytes and
  // never unlink a replacement. Restoring the prior owned leaf must let
  // publication continue normally rather than poison the entire cache.
  if(!cache.rename("2.jpg","2.saved")||!cache.mkdir("2.jpg"))return 113;
  if(!art.preview(4,red).isEmpty()||QFileInfo::exists(cache.filePath("4.jpg"))||
     bytes(three)!=threeBytes||bytes(cache.filePath("2.saved"))!=twoBytes||!QFileInfo(cache.filePath("2.jpg")).isDir()||
     entries(cacheDir)!=QStringList({"2.jpg","2.saved","3.jpg","fallback.png"}))return 113;
  if(!cache.rmdir("2.jpg")||!cache.rename("2.saved","2.jpg"))return 114;
  const auto four=local(art.preview(4,red));
  if(four.isEmpty()||!QFile::exists(four)||QFile::exists(two)||bytes(three)!=threeBytes||
     entries(cacheDir)!=QStringList({"3.jpg","4.jpg","fallback.png"}))return 114;
 }
 if(QFileInfo::exists(cacheDir)||entries(root.absolutePath())!=original)return 108;
 // Directory identity fence: never write to, or remove, a replacement of
 // our own originally-created private name.
 QString replaced,saved,marker;
 {
  MprisArtwork art(root.absolutePath(),installed);
  replaced=QFileInfo(local(art.fallback())).absolutePath();saved=replaced+".retired";
  if(replaced.isEmpty()||!art.canPreview())return 109;
  marker=QDir(replaced).filePath("sentinel");
  // Rename the managed cache during publication, after the actual
  // temporary image has been encoded into the original RAM directory.
  // The final rename must be rejected; cleanup stays anchored to the
  // original directory and never writes into/removes the replacement.
  struct Replacement {QString path,saved,marker;bool done=false;};
  Replacement replacement{replaced,saved,marker};
  auto replace=+[](void* data){
   auto* r=static_cast<Replacement*>(data);
   if(!QDir().rename(r->path,r->saved)||!QDir().mkdir(r->path)||
      !QFile::setPermissions(r->path,QFileDevice::ReadOwner|QFileDevice::WriteOwner|QFileDevice::ExeOwner))return;
   QFile f(r->marker);r->done=f.open(QIODevice::WriteOnly)&&f.write("keep")==4;
  };
  if(!art.previewForTest(4,red,replace,&replacement).isEmpty()||!replacement.done||
     art.canPreview()||!art.preview(5,red).isEmpty()||art.fallback()!=fallbackUrl||
     entries(replaced)!=QStringList({"sentinel"})||
     entries(saved)!=QStringList({"fallback.png"}))return 111;
 }
 if(bytes(marker)!="keep"||!entries(saved).isEmpty()||entries(replaced)!=QStringList({"sentinel"}))return 112;
 std::puts("MYVID_ARTWORK_STORAGE_PASS lazy RAM-only fallback anchored atomic bounded previews failures identity");
 return 0;
}
#endif
int main(int argc,char** argv){
 if(argc==2&&std::strcmp(argv[1],"--version")==0){
  std::printf("MyVid %s\n",appVersion);return 0;
 }
#ifdef MYVID_QA
 const bool iconTest=argc==3&&QByteArray(argv[1])=="--self-test-icon";
 const bool artworkTest=argc==3&&QByteArray(argv[1])=="--self-test-artwork";
 if((iconTest||artworkTest)&&(qEnvironmentVariable("MYVID_ISOLATED_TEST")!="1"||qEnvironmentVariable("QT_QPA_PLATFORM")!="offscreen"))return 88;
 const auto testRoot=(iconTest||artworkTest)?QString::fromLocal8Bit(argv[2]):QString();
 qint64 perfStarted=0;if(argc==3&&QByteArray(argv[1])=="--self-test"){if(qEnvironmentVariableIsSet("MYVID_PERF_TEST"))perfStarted=myvidPerfMonotonicNs();qputenv("MYVID_QUIET_TEST","1");if(qEnvironmentVariable("MYVID_ISOLATED_TEST")=="1"&&(qEnvironmentVariable("MYVID_PREFS_TEST")=="write"||qEnvironmentVariable("MYVID_PREFS_TEST")=="read"||qEnvironmentVariable("MYVID_SUBTITLE_OUTLINE_PREFS_TEST")=="1"))qunsetenv("MYVID_TEST_NO_PREFS");else qputenv("MYVID_TEST_NO_PREFS","1");}QElapsedTimer startup;startup.start();
 #endif
 QApplication app(argc,argv);
#ifdef MYVID_QA
 if(iconTest)return launcherAssetSelftest(testRoot);
 if(artworkTest)return artworkStorageSelftest(testRoot);
#endif
 const auto arguments=media_sources::remoteArguments(app.arguments().mid(1)).values;
 if(!arguments.isEmpty()){
  auto bus=QDBusConnection::sessionBus();
  auto* iface=bus.interface();
  if(iface&&iface->isServiceRegistered("org.myvid.Queue").value()){
   auto message=QDBusMessage::createMethodCall("org.myvid.Queue","/org/mpris/MediaPlayer2","org.myvid.Queue","Enqueue");
   message<<arguments;
   auto reply=bus.call(message,QDBus::Block,2000);
   if(reply.type()==QDBusMessage::ReplyMessage)return 0;
   if(reply.errorName()!="org.freedesktop.DBus.Error.ServiceUnknown"&&reply.errorName()!="org.freedesktop.DBus.Error.NameHasNoOwner"){
    qWarning("Could not add URLs to running MyVid: %s",qPrintable(reply.errorMessage()));return 1;
   }
  }
 }

#ifdef MYVID_QA
 auto mark=[&](const char* name){if(qEnvironmentVariableIsSet("MYVID_STARTUP_PROFILE"))fprintf(stderr,"%s: %lld ms\n",name,static_cast<long long>(startup.elapsed()));};mark("Qt application");
#endif
 std::setlocale(LC_NUMERIC,"C");app.setApplicationName("myvid");app.setApplicationDisplayName(QStringLiteral("MyVid"));app.setApplicationVersion(QString::fromLatin1(appVersion));app.setDesktopFileName("myvid");app.setWindowIcon(QIcon(":/myvid.svg"));smallthingz::installThinScrollStyle(app);
 QA_ONLY(if(argc==3&&QByteArray(argv[1])=="--self-test"&&qEnvironmentVariable("MYVID_ISOLATED_TEST")=="1"&&qEnvironmentVariableIsSet("MYVID_SYSTEM_THEME_TEST")&&qEnvironmentVariable("MYVID_TEST_SYSTEM_ICONS")=="1")app.setProperty("myvidTestNativeIconTheme",QIcon::themeName());)
 smallthingz::DesktopTheme theme({{QStringLiteral("frostPopup")},{QStringLiteral("mywm")}});QA_ONLY(mark("Theme");)app.setStyleSheet(smallthingz::myvid::applicationStyleSheet());theme.trackStyles();void* p=my_new();QA_ONLY(mark("Backend");)if(!p)return 1;
 int rc;
 {Window w(p);
#ifdef MYVID_QA
  mark("Widgets");if(!QA_ENV_SET("MYVID_HEADLESS_TEST")||qEnvironmentVariableIsSet("MYVID_TEST_SUB_DIALOG")||qEnvironmentVariableIsSet("MYVID_TEST_MENU")||qEnvironmentVariableIsSet("MYVID_TEST_FILE_PANEL"))w.show();
  if(qEnvironmentVariableIsSet("MYVID_STARTUP_PROFILE"))fprintf(stderr,"Window show returned: %lld ms\n",static_cast<long long>(startup.elapsed()));
  auto launch=[&]{if(app.arguments().size()==3&&app.arguments()[1]=="--self-test")w.selftest(app.arguments()[2],perfStarted);else w.initial(app.arguments().mid(1));};
  if(app.arguments().size()==3&&app.arguments()[1]=="--self-test"&&qEnvironmentVariable("MYVID_ISOLATED_TEST")=="1"&&qEnvironmentVariableIntValue("MYVID_WHEEL_TEST_EARLY")==1)launch();else QTimer::singleShot(16,&w,launch);
  QTimer latency;QElapsedTimer latencyClock;qint64 worst=0,total=0;int samples=0;
  if(qEnvironmentVariableIsSet("MYVID_UI_PROFILE")){latency.setTimerType(Qt::PreciseTimer);latency.setInterval(10);latencyClock.start();QObject::connect(&latency,&QTimer::timeout,&w,[&]{auto delta=latencyClock.restart();auto late=qMax<qint64>(0,delta-10);worst=qMax(worst,late);total+=late;++samples;});latency.start();}
  rc=app.exec();if(samples)fprintf(stderr,"UI timer lateness: mean %.2f ms, max %lld ms, samples %d\n",double(total)/samples,static_cast<long long>(worst),samples);
#else
  w.show();QTimer::singleShot(16,&w,[&]{w.initial(app.arguments().mid(1));});rc=app.exec();
#endif
 }
 my_drop(p);return rc;
}
