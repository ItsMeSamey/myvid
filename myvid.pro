QT += widgets openglwidgets concurrent dbus
CONFIG += c++17 release
CONFIG -= debug
# Test-only code is absent by default, including optimized release builds.
equals(MYVID_QA, 1): DEFINES += MYVID_QA
TEMPLATE = app
TARGET = myvid
isEmpty(MYVID_BUILD_VERSION): MYVID_BUILD_VERSION = dev
DEFINES += MYVID_BUILD_VERSION=\\\"$$MYVID_BUILD_VERSION\\\"
# The verified archive is staged before qmake by build.sh.
UI_ROOT = "$$(SMALLTHINGZ_UI)"
isEmpty(UI_ROOT): error(Stage the pinned SmallThingz UI before qmake)
MYVID_CHROME_INCLUDE = "$$UI_ROOT/qt/applications/myvid/include"
MYVID_WIDGETS_INCLUDE = "$$UI_ROOT/qt/include"
!exists("$$MYVID_CHROME_INCLUDE/smallthingz/myvid/frost_chrome.hpp"): error(Missing pinned MyVid chrome)
!exists("$$MYVID_WIDGETS_INCLUDE/smallthingz/desktop_theme.hpp"): error(Missing pinned shared Qt widgets)
INCLUDEPATH += $$MYVID_CHROME_INCLUDE $$MYVID_WIDGETS_INCLUDE
SOURCES += ui/main.cpp
LIBS += -L$$PWD/target/release -lmyvid -larchive -lcurl -lavformat -lavcodec -lavutil -lswresample -lswscale -lavfilter -lass -lpulse -lGL -ldl -lpthread -lm
PRE_TARGETDEPS += $$PWD/target/release/libmyvid.a
QMAKE_CXXFLAGS_RELEASE -= -O2
QMAKE_CXXFLAGS_RELEASE += -O3 -flto
!equals(MYVID_PORTABLE, 1): QMAKE_CXXFLAGS_RELEASE += -march=native
QMAKE_LFLAGS_RELEASE += -flto -Wl,--gc-sections

RESOURCES += packaging/myvid.qrc "$$UI_ROOT/qt/applications/myvid/resources/myvid_icon.qrc"
