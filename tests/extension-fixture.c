/*
 * Independent test provider for Harbor's native extension host. These function
 * signatures and interface slots describe the public 4.1 ABI. The fixture uses
 * only GIO and GObject headers. The executable supplies the extension symbols.
 */
#include <gio/gio.h>
#include <string.h>

typedef GObject Object;
typedef const char *Text;
typedef struct {
    GTypeInterface base;
    GList *(*files)(Object *, GList *);
    GList *(*background)(Object *, Object *);
} MenuAPI;
typedef struct {
    GTypeInterface base;
    GList *(*columns)(Object *);
} ColumnAPI;
typedef struct {
    GTypeInterface base;
    GList *(*models)(Object *, GList *);
} PropertiesAPI;
typedef struct {
    GTypeInterface base;
    int (*update)(Object *, Object *, GClosure *, gpointer *);
    void (*cancel)(Object *, gpointer);
} InfoAPI;

extern GType nautilus_menu_provider_get_type(void);
extern GType nautilus_column_provider_get_type(void);
extern GType nautilus_properties_model_provider_get_type(void);
extern GType nautilus_info_provider_get_type(void);
extern GType nautilus_properties_item_get_type(void);
extern Object *nautilus_menu_item_new(Text, Text, Text, Text);
extern Object *nautilus_menu_new(void);
extern void nautilus_menu_append_item(Object *, Object *);
extern void nautilus_menu_item_set_submenu(Object *, Object *);
extern GList *nautilus_menu_get_items(Object *);
extern void nautilus_menu_item_list_free(GList *);
extern Object *nautilus_column_new(Text, Text, Text, Text);
extern Object *nautilus_properties_model_new(Text, GListModel *);
extern Object *nautilus_properties_item_new(Text, Text);
extern GListModel *nautilus_properties_model_get_model(Object *);
extern Text nautilus_properties_item_get_value(Object *);
extern char *nautilus_file_info_get_uri(Object *);
extern char *nautilus_file_info_get_name(Object *);
extern GFile *nautilus_file_info_get_location(Object *);
extern Object *nautilus_file_info_lookup(GFile *);
extern GList *nautilus_file_info_list_copy(GList *);
extern void nautilus_file_info_list_free(GList *);
extern gboolean nautilus_file_info_is_directory(Object *);
extern void nautilus_file_info_add_string_attribute(Object *, Text, Text);
extern char *nautilus_file_info_get_string_attribute(Object *, Text);
extern void nautilus_file_info_add_emblem(Object *, Text);
extern void nautilus_info_provider_update_complete_invoke(GClosure *, Object *, gpointer, int);

#define ATTRIBUTE "fixture::status"
#define TITLE "Harbor Fixture"

static void record_uri(Object *item, gpointer data) {
    (void)data;
    g_autofree char *path = g_build_filename(g_get_user_state_dir(), "harbor-fixture-activated", NULL);
    g_assert_true(g_file_set_contents(path, g_object_get_data(item, "uri"), -1, NULL));
}

static Object *action(Text name, Text label, Object *file) {
    Object *item = nautilus_menu_item_new(name, label, NULL, NULL);
    g_object_set_data_full(item, "uri", nautilus_file_info_get_uri(file), g_free);
    g_signal_connect(item, "activate", G_CALLBACK(record_uri), NULL);
    return item;
}

static GList *file_items(Object *provider, GList *files) {
    (void)provider;
    if (!files)
        return NULL;
    Object *parent = nautilus_menu_item_new("fixture", TITLE, NULL, "folder-symbolic");
    Object *menu = nautilus_menu_new();
    g_autoptr(GObject) enabled = action("record", "Record Selection", files->data);
    g_autoptr(GObject) disabled = action("disabled", "Unavailable", files->data);
    g_object_set(disabled, "sensitive", FALSE, NULL);
    nautilus_menu_append_item(menu, enabled);
    nautilus_menu_append_item(menu, disabled);
    GList *children = nautilus_menu_get_items(menu);
    g_assert_true(children->data == enabled && children->next->data == disabled);
    nautilus_menu_item_list_free(children);
    nautilus_menu_item_set_submenu(parent, menu);
    return g_list_prepend(NULL, parent);
}

static GList *background_items(Object *provider, Object *folder) {
    (void)provider;
    if (!nautilus_file_info_is_directory(folder))
        return NULL;
    return g_list_prepend(NULL, action("folder", "Record Folder", folder));
}

static GList *columns(Object *provider) {
    (void)provider;
    Object *column = nautilus_column_new("fixture-status", ATTRIBUTE, "Fixture Status", "Asynchronous status");
    g_object_set(column, "visible", TRUE, NULL);
    guint quark = 0;
    g_object_get(column, "attribute-q", &quark, NULL);
    g_assert_cmpstr(g_quark_to_string(quark), ==, ATTRIBUTE);
    return g_list_prepend(NULL, column);
}

static GList *models(Object *provider, GList *files) {
    (void)provider;
    if (!files)
        return NULL;
    g_autoptr(GListStore) rows = g_list_store_new(nautilus_properties_item_get_type());
    GList *copy = nautilus_file_info_list_copy(files);
    for (GList *cur = copy; cur; cur = cur->next) {
        g_autofree char *name = nautilus_file_info_get_name(cur->data);
        g_autoptr(GObject) row = nautilus_properties_item_new("Selected", name);
        g_assert_cmpstr(nautilus_properties_item_get_value(row), ==, name);
        g_list_store_append(rows, row);
    }
    nautilus_file_info_list_free(copy);
    Object *model = nautilus_properties_model_new(TITLE, G_LIST_MODEL(rows));
    g_assert_true(nautilus_properties_model_get_model(model) == G_LIST_MODEL(rows));
    return g_list_prepend(NULL, model);
}

typedef struct {
    Object *provider;
    Object *file;
    GClosure *callback;
    guint source;
} Pending;

static gboolean finish_update(gpointer data) {
    Pending *job = data;
    g_autoptr(GFile) location = nautilus_file_info_get_location(job->file);
    g_autoptr(GObject) file = nautilus_file_info_lookup(location);
    g_assert_true(file == job->file);
    Text value = nautilus_file_info_is_directory(file) ? "Folder ready" : "File ready";
    nautilus_file_info_add_string_attribute(file, ATTRIBUTE, value);
    g_autofree char *stored = nautilus_file_info_get_string_attribute(file, ATTRIBUTE);
    g_assert_cmpstr(stored, ==, value);
    nautilus_file_info_add_emblem(file, "emblem-ok-symbolic");
    nautilus_info_provider_update_complete_invoke(job->callback, job->provider, job, 0);
    return G_SOURCE_REMOVE;
}

static void free_update(gpointer data) {
    Pending *job = data;
    g_object_unref(job->provider);
    g_object_unref(job->file);
    g_closure_unref(job->callback);
    g_free(job);
}

static int update(Object *provider, Object *file, GClosure *callback, gpointer *handle) {
    Pending *job = g_new0(Pending, 1);
    job->provider = g_object_ref(provider);
    job->file = g_object_ref(file);
    job->callback = g_closure_ref(callback);
    *handle = job;
    job->source = g_idle_add_full(G_PRIORITY_DEFAULT_IDLE, finish_update, job, free_update);
    return 2;  // In progress. No metadata exists until the idle callback runs.
}

static void cancel(Object *provider, gpointer handle) {
    Pending *job = handle;
    g_assert_true(provider == job->provider);
    g_source_remove(job->source);
}

static void menus_init(MenuAPI *api) {
    api->files = file_items;
    api->background = background_items;
}
static void columns_init(ColumnAPI *api) { api->columns = columns; }
static void properties_init(PropertiesAPI *api) { api->models = models; }
static void info_init(InfoAPI *api) {
    api->update = update;
    api->cancel = cancel;
}

typedef struct { GObject base; } HarborFixture;
typedef struct { GObjectClass base; } HarborFixtureClass;
G_DEFINE_DYNAMIC_TYPE_EXTENDED(HarborFixture, harbor_fixture, G_TYPE_OBJECT, 0,
    G_IMPLEMENT_INTERFACE_DYNAMIC(nautilus_menu_provider_get_type(), menus_init)
    G_IMPLEMENT_INTERFACE_DYNAMIC(nautilus_column_provider_get_type(), columns_init)
    G_IMPLEMENT_INTERFACE_DYNAMIC(nautilus_properties_model_provider_get_type(), properties_init)
    G_IMPLEMENT_INTERFACE_DYNAMIC(nautilus_info_provider_get_type(), info_init))

static void harbor_fixture_init(HarborFixture *self) { (void)self; }
static void harbor_fixture_class_init(HarborFixtureClass *cls) { (void)cls; }
static void harbor_fixture_class_finalize(HarborFixtureClass *cls) { (void)cls; }

static void check_maps(void) {
    g_autofree char *maps = NULL;
    g_assert_true(g_file_get_contents("/proc/self/maps", &maps, NULL, NULL));
    g_assert_null(strstr(maps, "/libnautilus-extension"));
}

void nautilus_module_initialize(GTypeModule *module) {
    check_maps();
    harbor_fixture_register_type(module);
    // Provider diagnostics must not corrupt the host's JSON on stdout.
    g_print("Harbor fixture loaded\n");
}

void nautilus_module_list_types(const GType **types, int *length) {
    static GType type;
    type = harbor_fixture_get_type();
    *types = &type;
    *length = 1;
}

void nautilus_module_shutdown(void) {
    check_maps();
    g_print("Harbor fixture unloaded\n");
}
