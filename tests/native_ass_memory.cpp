// Test-only: exact production Rust static archive, no Qt/GL/audio/device.
#include "ui/video_memory.hpp"
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <string>
#include <thread>
#include <stdexcept>
#include <vector>
#include <algorithm>
extern "C" {
void* my_new();void my_drop(void*);
void my_open(void*,const char*,bool);
int my_cmd(void*,const char*,const char*,const char*);
char* my_prop(void*,const char*);void my_free(char*);
void my_video_expect(void*,bool);
void* my_video_renderer_new(void*,bool);void my_video_renderer_drop(void*);
bool my_video_memory_stats(void*,video_memory::CoreMemory*,size_t);
struct Subtitle {uint64_t id;unsigned width,height;float x,y,w,h;const uint8_t* rgba;};
int my_video_subtitle(void*,Subtitle*);
}
using namespace std::chrono_literals;
static void require(bool value,const char* detail){if(!value)throw std::runtime_error(detail);}
struct Player {
 void* core=my_new();void* renderer=nullptr;
 Player(){require(core!=nullptr,"core creation");renderer=my_video_renderer_new(core,true);require(renderer!=nullptr,"renderer receipt");}
 ~Player(){if(renderer)my_video_renderer_drop(renderer);if(core)my_drop(core);}
 std::string get(const char* key){char* raw=my_prop(core,key);if(!raw)return {};std::string v(raw);my_free(raw);return v;}
 void set(const char* key,const char* value){require(my_cmd(core,"set",key,value)==0,"command admission");}
 double time(){try{return std::stod(get("time-pos"));}catch(...){return -1;}}
 Subtitle sub(){const auto deadline=std::chrono::steady_clock::now()+1s;for(;;){Subtitle b{};const int rc=my_video_subtitle(renderer,&b);if(rc!=-2){require(rc>=0,"subtitle receipt");return rc==1?b:Subtitle{};}require(std::chrono::steady_clock::now()<deadline,"subtitle publication stayed busy");std::this_thread::sleep_for(1ms);}}
 video_memory::CoreMemory stats(){video_memory::CoreMemory m{};require(my_video_memory_stats(core,&m,sizeof m),"numeric ABI");return m;}
};
template<class F> static void waitFor(const char* what,F ready){
 const auto deadline=std::chrono::steady_clock::now()+10s;
 while(!ready()){if(std::chrono::steady_clock::now()>=deadline)throw std::runtime_error(what);std::this_thread::sleep_for(15ms);}
}
static void validBitmap(const Subtitle& s){
 require(s.id&&s.width&&s.height&&s.rgba,"native styled bitmap");
 require(uint64_t(s.width)*s.height*4<=16*1024*1024,"cropped bitmap bound");
}
static void central(const Subtitle& s){
 validBitmap(s);require(std::abs(s.x+s.w*.5f-.5f)<.03f&&std::abs(s.y+s.h*.5f-.5f)<.05f,"authored position");
}
static void dialogue(const Subtitle& s){
 validBitmap(s);require(std::abs(s.x+s.w*.5f-.5f)<.04f&&s.y+s.h*.5f>.70f,"ordinary bottom dialogue layout");
}
static bool green(const Subtitle& s){
 validBitmap(s);
 for(size_t i=0,n=size_t(s.width)*s.height*4;i<n;i+=4){const auto* q=s.rgba+i;if(q[1]>200&&q[0]<30&&q[2]<30&&q[3]>200)return true;}
 return false;
}
static std::vector<uint8_t> copyPixels(const Subtitle& s){validBitmap(s);return {s.rgba,s.rgba+size_t(s.width)*s.height*4};}
static bool sameGeometry(const Subtitle& a,const Subtitle& b){
 return b.id&&a.width==b.width&&a.height==b.height&&std::abs(a.x-b.x)<.0001f&&std::abs(a.y-b.y)<.0001f&&std::abs(a.w-b.w)<.0001f&&std::abs(a.h-b.h)<.0001f;
}
static bool scaleAt(Player& p,double v){try{return std::abs(std::stod(p.get("sub-scale"))-v)<.001;}catch(...){return false;}}
static void checkDialogueScale(Player& p,const Subtitle& original,bool custom){
 const auto at=p.time();dialogue(original);if(custom)require(green(original),"authored custom color at baseline");
 const auto originalPixels=copyPixels(original);
 p.set("sub-scale","1.5");waitFor("paused ordinary dialogue scaling",[&]{auto q=p.sub();return scaleAt(p,1.5)&&q.id&&q.id!=original.id&&q.width>original.width*13/10;});
 auto enlarged=p.sub();dialogue(enlarged);if(custom)require(green(enlarged),"authored custom color after scale");
 require(std::abs(p.time()-at)<.12,"paused time unchanged during dialogue scale");
 p.set("sub-scale","1");waitFor("ordinary dialogue exact geometry restoration",[&]{auto q=p.sub();return scaleAt(p,1)&&sameGeometry(original,q)&&copyPixels(q)==originalPixels;});
 require(std::abs(p.time()-at)<.12,"paused time unchanged after restoring scale");
}
int main(int argc,char** argv){
 try{
  require(argc==2,"synthetic clip path");Player p;
  video_memory::CoreMemory sentinel{};sentinel.actor_snapshot_known=42;
  require(!my_video_memory_stats(p.core,&sentinel,sizeof sentinel-1)&&sentinel.actor_snapshot_known==42,"wrong ABI size leaves output untouched");
  p.set("sub-scale","1");my_open(p.core,argv[1],false);
  my_video_expect(p.core,true);
  waitFor("first authored cue and actual software decoder", [&]{auto m=p.stats();return p.time()>=.25&&p.time()<1.7&&p.sub().id&&m.actor_snapshot_known&&m.last_frame.known;});
  p.set("pause","yes");waitFor("paused first cue",[&]{return p.get("pause")=="yes";});
  auto a=p.sub();dialogue(a);require(p.get("sub-text").empty(),"no duplicate label");
  checkDialogueScale(p,a,false);
  std::puts("VID68_ASS_DEFAULT_DIALOGUE_SCALE_RESTORE_PASS");
  video_memory::CoreMemory m{};waitFor("current nonblocking numeric snapshot",[&]{m=p.stats();return m.actor_snapshot_known&&m.last_frame.known&&m.presentation_queue_known;});
  require(m.decoder_present&&m.coded_known&&m.coded_width>=640&&m.coded_height>=360,"coded geometry");
  require(m.last_frame.known&&m.last_frame.width==640&&m.last_frame.height==360&&m.last_frame.backend==1&&m.last_frame.component_depth==8&&m.last_frame.pitch0>=640,"actual software frame receipt");
  require(!m.codec_pool.shape_known&&!m.last_frame.output_pool.shape_known,"software must not claim hardware pool");
  require(m.presentation_queue_known&&m.presentation_queue_count<=m.presentation_queue_limit,"independent bounded presentation queue");
  p.set("sub-ass-override","force");waitFor("explicit player plain style",[&]{return p.get("sub-text")=="Sample"&&!p.sub().id;});
  p.set("sub-ass-override","scale");waitFor("native style restored",[&]{return p.get("sub-text").empty()&&p.sub().id;});
  p.set("sub-visibility","no");waitFor("paused subtitle disabled",[&]{return p.get("sub-visibility")=="no"&&!p.sub().id;});
  p.set("sub-visibility","yes");waitFor("paused subtitle enabled",[&]{return p.get("sub-bitmap-active")=="yes"&&p.sub().id;});
  my_video_expect(p.core,false);waitFor("hidden native bitmap retired",[&]{return p.get("sub-bitmap-active")=="no"&&!p.sub().id;});
  my_video_expect(p.core,true);waitFor("paused native bitmap restored on exposure",[&]{return p.get("sub-bitmap-active")=="yes"&&p.sub().id;});
  p.set("pause","no");
  waitFor("authored larger ordinary dialogue", [&]{auto q=p.sub();return p.time()>2.2&&p.time()<3.7&&q.id&&q.width>a.width*14/10;});
  p.set("pause","yes");waitFor("paused second cue",[&]{return p.get("pause")=="yes";});
  auto larger=p.sub();checkDialogueScale(p,larger,true);
  std::puts("VID68_ASS_CUSTOM_DIALOGUE_SCALE_RESTORE_PASS");
  p.set("pause","no");
  waitFor("distinct positioned Default cue",[&]{auto q=p.sub();return p.time()>4.2&&p.time()<5.6&&q.id&&std::abs(q.y+q.h*.5f-.5f)<.05f;});
  p.set("pause","yes");waitFor("paused positioned cue",[&]{return p.get("pause")=="yes";});
  auto positioned=p.sub();central(positioned);const auto positionedPixels=copyPixels(positioned);const auto positionedAt=p.time();
  // ASS_OVERRIDE_DEFAULT deliberately applies the font-scale setting to
  // this positioned text too. Its authored anchor, style and paused time
  // remain intact, and restoring scale must recover the exact pixels.
  p.set("sub-scale","1.5");waitFor("positioned Default text scaling",[&]{auto q=p.sub();return scaleAt(p,1.5)&&q.id&&q.id!=positioned.id&&q.width>positioned.width*13/10&&q.height>positioned.height*12/10;});
  auto enlarged=p.sub();central(enlarged);
  require(std::abs(enlarged.x+enlarged.w*.5f-positioned.x-positioned.w*.5f)<.03f&&std::abs(enlarged.y+enlarged.h*.5f-positioned.y-positioned.h*.5f)<.05f,"positioned authored anchor preserved");
  require(std::abs(p.time()-positionedAt)<.12,"positioned paused time unchanged");
  p.set("sub-scale","1");waitFor("positioned Default exact geometry and pixel restoration",[&]{auto q=p.sub();return scaleAt(p,1)&&sameGeometry(positioned,q)&&copyPixels(q)==positionedPixels;});
  require(std::abs(p.time()-positionedAt)<.12,"positioned paused time unchanged after restoring scale");
  std::puts("VID95_ASS_POSITIONED_DEFAULT_SCALE_RESTORE_PASS");
  require(my_cmd(p.core,"stop","","")==0,"stop admission");
  waitFor("retired actor memory metadata",[&]{auto stopped=p.stats();return stopped.actor_snapshot_known&&!stopped.decoder_present&&!stopped.last_frame.known&&!p.sub().id;});
  std::puts("VID68_EXACT_CORE_ASS_MEMORY_PASS");return 0;
 }catch(const std::exception& e){std::fprintf(stderr,"VID68 core fixture failed: %s\n",e.what());return 1;}
}
