#pragma once
#include <cstdint>
#include <cstddef>
struct SeekUiView {
 uint64_t serial,requestedTicket;
 double requestedPosition;
 uint64_t scrubTicket,scrubSerial;
 double scrubOrigin;
 int32_t scrubPosition;
 uint8_t canOffer,scrubbing,explicitStop,reserved;
 double lastMs;
};
static_assert(sizeof(SeekUiView)==64,"SeekUiView ABI");
extern "C" {
 void* my_ui_seek_new();
 void my_ui_seek_drop(void*);
 SeekUiView my_ui_seek_view(void*);
 void my_ui_seek_source(void*,uint64_t);
 void my_ui_seek_stop_state(void*,uint8_t);
 uint8_t my_ui_seek_begin(void*,uint64_t,double);
 double my_ui_seek_cancel(void*,uint8_t);
 int32_t my_ui_seek_preview(void*,int32_t,uint64_t,uint8_t,uint8_t);
 void my_ui_seek_offered(void*,uint64_t,uint64_t);
 double my_ui_seek_target(void*,double,uint8_t,double,double);
 void my_ui_seek_requested(void*,uint64_t,double,uint64_t);
 uint8_t my_ui_seek_settle(void*,uint64_t,uint8_t,uint8_t,uint8_t,uint64_t);
}
struct UiProperty { size_t keyOffset,keyLen,valueOffset,valueLen; };
struct UiPropertyView {
 uint64_t serial; uint8_t valid,reserved[7];
 const char* text; const UiProperty* properties; size_t count;
 const char* lists; size_t listLen,statusOffset,statusLen;
};
extern "C" {
 void* my_ui_snapshot_new();
 void my_ui_snapshot_drop(void*);
 UiPropertyView my_ui_snapshot_read(void*,void*,uint64_t,uint64_t);
}
struct UiKeyAction{int32_t action,amount;};
extern "C" UiKeyAction my_ui_key(int32_t,uint8_t,uint8_t,uint8_t,uint8_t,uint8_t,uint8_t);
extern "C" {
 void* my_ui_sub_new(const char*,uint64_t);
 void my_ui_sub_drop(void*);
 int32_t my_ui_sub_search(void*,int32_t);
 char* my_ui_sub_results(void*,const char*);
 uint8_t my_ui_sub_download(void*,int64_t);
 uint8_t my_ui_sub_downloaded(void*,const char*,uint64_t);
}
