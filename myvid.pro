QT += widgets openglwidgets concurrent dbus
CONFIG += c++17 release
CONFIG -= debug
TEMPLATE = app
TARGET = myvid
SOURCES += ui/main.cpp
LIBS += -L$$PWD/target/release -lmyvid -larchive -lcurl -lmpv -ldl -lpthread -lm
PRE_TARGETDEPS += $$PWD/target/release/libmyvid.a
QMAKE_CXXFLAGS_RELEASE -= -O2
QMAKE_CXXFLAGS_RELEASE += -O3 -flto
!equals(MYVID_PORTABLE, 1): QMAKE_CXXFLAGS_RELEASE += -march=native
QMAKE_LFLAGS_RELEASE += -flto -Wl,--gc-sections

RESOURCES += packaging/myvid.qrc

equals(MYVID_NATIVE, 1) {
 DEFINES += MYVID_NATIVE
 LIBS += -lavformat -lavcodec -lavutil -lswresample -lpulse-simple
}
