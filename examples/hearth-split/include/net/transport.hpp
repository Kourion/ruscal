#pragma once
// A C-style transport API: opaque handle, typedef'd callback, void* user data.

extern "C" {

typedef void (*message_callback)(const char* payload, void* user);

struct transport;  // opaque

transport* transport_open(const char* endpoint);
void transport_set_callback(transport* t, message_callback callback, void* user);
int transport_poll(transport* t);  // delivers queued messages, returns how many
void transport_close(transport* t);

}  // extern "C"
